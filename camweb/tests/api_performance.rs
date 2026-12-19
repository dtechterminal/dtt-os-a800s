//! Performance mode (API.md §17) and clip telemetry (§8.7) through dtt-core's client, against
//! the mock camera with perfd and its simulated GPS in the process.

mod common;

use std::time::{Duration, Instant};

use common::{Opts, test_server_opts};
use dtt_core::client::ClientError;
use dtt_core::events::{EventKind, MessageType};
use dtt_core::performance::TestSetup;
use dtt_core::telemetry::{GpsInfo, Header, Record, Writer};

fn api_code(e: ClientError) -> (u16, String) {
    match e {
        ClientError::Api { status, code, .. } => (status, code),
        other => panic!("not an API error: {other:?}"),
    }
}

#[test]
fn performance_end_to_end() {
    let ts = test_server_opts(Opts {
        performance: Some(20.0),
        ..Opts::default()
    });
    let phone = ts.pair("phone");
    let c = &phone.client;
    let h = c.hello().unwrap();
    assert!(h.features.iter().any(|f| f == "performance"));
    assert!(h.features.iter().any(|f| f == "telemetry"));
    assert_eq!(c.performance_presets().unwrap().len(), 4);
    let t = c
        .set_performance_test(&TestSetup {
            kind: String::new(),
            preset: Some("0_100_kmh".into()),
            start_speed_mps: 0.0,
            end_speed_mps: 0.0,
            rollout: false,
            trigger: None,
            accel_trigger_g: None,
            unit: None,
            end_distance_m: None,
        })
        .unwrap();
    assert_eq!(t.kind, "accel");
    assert!((t.end_speed_mps - 100.0 / 3.6).abs() < 1e-9);
    // Lap session without a line.
    assert_eq!(
        api_code(c.lap_start().unwrap_err()),
        (409, "no_line".into())
    );
    // A distance test (API.md §17.3): the quarter mile from a standing start.
    let q = c
        .set_performance_test(&TestSetup {
            kind: "accel".into(),
            preset: Some("custom".into()),
            start_speed_mps: 0.0,
            end_speed_mps: 0.0,
            rollout: true,
            trigger: None,
            accel_trigger_g: None,
            unit: Some("mph".into()),
            end_distance_m: Some(402.336),
        })
        .unwrap();
    assert_eq!(q.end_distance_m, Some(402.336));
    assert_eq!(q.label(), "1/4 mile");
    let rolling = TestSetup {
        start_speed_mps: 10.0,
        rollout: false,
        ..q.clone()
    };
    assert_eq!(
        api_code(c.set_performance_test(&rolling).unwrap_err()).0,
        400
    );
    let t = c.set_performance_test(&t).unwrap();
    // Bad custom setup.
    let bad = TestSetup {
        kind: "accel".into(),
        start_speed_mps: 30.0,
        end_speed_mps: 10.0,
        ..t.clone()
    };
    let bad = TestSetup {
        preset: Some("custom".into()),
        ..bad
    };
    assert_eq!(api_code(c.performance_arm(Some(&bad)).unwrap_err()).0, 400);
    // Constellation setting.
    c.set_performance_gps_mode("gps_bds_glonass").unwrap();
    assert_eq!(
        api_code(c.set_performance_gps_mode("galileo").unwrap_err()).0,
        400
    );
    let end = Instant::now() + Duration::from_secs(10);
    // The section reaches camweb on perfd's next state line.
    let mode = loop {
        let m = c.performance().unwrap().gps.and_then(|g| g.mode);
        if m.as_deref() == Some("gps_bds_glonass") || Instant::now() > end {
            break m;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(mode.as_deref(), Some("gps_bds_glonass"));

    // Live samples on the opted-in events socket, then the result event.
    let mut ev = c.open_events_with(None, true).unwrap();
    c.performance_arm(None).unwrap();
    let end = Instant::now() + Duration::from_secs(90);
    let mut samples = 0;
    let mut result = None;
    while Instant::now() < end && result.is_none() {
        let m = ev.next_message().unwrap();
        if m.msg_type == MessageType::Performance {
            let s = m.performance().unwrap().unwrap();
            assert_eq!(s.satellites, Some(14));
            samples += 1;
        }
        if let Some(Ok(e)) = m.event()
            && let EventKind::PerformanceResult {
                result_id, time_s, ..
            } = e.kind
        {
            result = Some((result_id, time_s));
        }
    }
    let (id, time_s) = result.expect("a result within 90 s");
    assert!(samples > 10, "{samples} live samples");
    assert!(
        (time_s.unwrap() - 100.0 / 3.6 / 4.5).abs() < 0.05,
        "{time_s:?}"
    );
    // The test re-arms after a result; stop it so no second result comes.
    c.performance_cancel().unwrap();
    assert!(c.performance().unwrap().last_result_id.is_some());

    let page = c.performance_results(Some(10), None).unwrap();
    let item = page.items.iter().find(|i| i.id == id).expect("listed");
    assert_eq!(item.quality, "good");
    let d = c.performance_result(&id, Some(50)).unwrap();
    assert!(d.trace.len() <= 50 && d.trace.len() > 10);
    // The simulated straight falls 1 % (perf::sim::GRADE), and the trace carries altitude.
    let slope = item.slope_pct.expect("slope");
    assert!((slope + 1.0).abs() < 0.3, "slope {slope}");
    assert!(item.elevation_change_m.unwrap() < 0.0);
    assert!(item.trap_speed_mps.is_none());
    assert!(d.trace.iter().all(|p| p.alt_m.is_some()));
    let csv = c.export_performance_result(&id, "csv").unwrap();
    assert!(csv.starts_with("time_utc,t_s,distance_m,"));
    let vbo = c.export_performance_result(&id, "vbo").unwrap();
    assert!(vbo.starts_with("File created on ") && vbo.contains("[data]\r\n"));
    assert_eq!(
        api_code(c.export_performance_result(&id, "xls").unwrap_err()).0,
        400
    );
    c.delete_performance_result(&id).unwrap();
    assert_eq!(
        api_code(c.performance_result(&id, None).unwrap_err()),
        (404, "not_found".into())
    );
}

#[test]
fn telemetry_jsonl_srt_and_delete() {
    let ts = test_server_opts(Opts {
        performance: Some(1.0),
        ..Opts::default()
    });
    let phone = ts.pair("phone");
    let c = &phone.client;
    let sd = ts.state.v1.dev.sd_root().to_path_buf();
    let base = "NO20261218-100000-000009";
    let id = format!("Normal/{base}");
    std::fs::create_dir_all(sd.join("Normal/Front")).unwrap();
    let clip = sd.join(format!("Normal/Front/{base}F.mp4"));
    std::fs::write(&clip, b"x").unwrap();
    // Not a recent file (recent ones are protected while recording).
    std::fs::File::options()
        .write(true)
        .open(&clip)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    assert_eq!(
        api_code(c.clip_telemetry(&id).unwrap_err()),
        (404, "no_telemetry".into())
    );
    let start = dtt_core::telemetry::parse_local_ms("2026-12-18T10:00:00.000").unwrap();
    let mut w = Writer::new(&sd);
    w.start(
        &Header::new(
            &id,
            start,
            "name",
            "test",
            GpsInfo {
                receiver: None,
                rate_hz: 2.0,
            },
            None,
        ),
        &[],
    )
    .unwrap();
    for i in 0..4 {
        w.push(&Record {
            t_ms: start - 3_600_000 + i * 500,
            offset_ms: 3_600_000,
            lat: Some(52.5),
            lon: Some(13.4),
            speed_mps: Some(10.0),
            fix: 3,
            sats: Some(9),
            ..Default::default()
        })
        .unwrap();
    }
    w.close().unwrap();
    let t = c.clip_telemetry(&id).unwrap();
    assert_eq!(t.records.len(), 4);
    assert_eq!(t.header.unwrap().clip_id, id);
    let srt = c.clip_telemetry_text(&id, "srt", true).unwrap();
    assert!(srt.starts_with("1\r\n00:00:00,000 --> 00:00:00,500\r\n2026-12-18 10:00:00"));
    assert!(srt.contains("22 mph"));
    // Listed with its telemetry; deleting the clip's last file removes it.
    let list = c
        .call_json("GET", &["files"], &[("category", "Normal".into())], None)
        .unwrap();
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(item["telemetry"], true);
    let r = c
        .delete_files(&[], std::slice::from_ref(&id), false)
        .unwrap();
    assert_eq!(r.deleted, vec![id.clone()], "{r:?}");
    assert!(!sd.join(format!("Normal/.tlm/{base}.jsonl")).exists());
}
