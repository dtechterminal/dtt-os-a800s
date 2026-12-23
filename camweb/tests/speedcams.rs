//! Speed cameras (API.md §18): `PUT`/`GET /api/v1/speedcams`, the speed-camera voice pack and
//! the settings, over raw signed HTTP against camweb in mock mode.

mod common;

use std::io::Write as _;

use common::{api, request, test_server};
use dtt_core::speedcams::VOICE_CLIPS;
use dtt_core::voicepack;
use serde_json::{Value, json};

fn gz(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b).unwrap();
    e.finish().unwrap()
}

fn list(version: &str, n: usize) -> Vec<u8> {
    let cams: Vec<String> = (0..n)
        .map(|i| {
            format!(
                r#"{{"id":"c{i}","lat":{},"lon":77.5,"type":"speed_fixed","limit_kmh":60,"bearing_deg":null,"bidirectional":true,"layer":"govt"}}"#,
                12.0 + i as f64 * 0.001
            )
        })
        .collect();
    gz(format!(
        r#"{{"format":"dtt-speedcams","v":1,"version":"{version}","fetched_at":"2026-12-20T06:00:00Z",
            "sources":[{{"name":"netbus","licence":"see netbus.in","attribution":"netbus.in","updated":"2026-12-19"}}],
            "cameras":[{}]}}"#,
        cams.join(",")
    )
    .as_bytes())
}

const GZ: (&str, &str) = ("Content-Type", "application/gzip");

#[test]
fn list_upload_summary_and_refusals() {
    let ts = test_server();
    let phone = ts.pair("Pixel");
    let signer = ts.signer(&phone.kid, phone.key);

    let h = api(ts.addr, "GET", "/api/v1/hello", None, false).json();
    assert!(
        h["features"]
            .as_array()
            .unwrap()
            .contains(&json!("speedcams"))
    );

    // Nothing yet: 404.
    let r = ts.signed(&signer, "GET", "/api/v1/speedcams", None, &[]);
    assert_eq!(r.status, 404, "{}", r.text());

    // Unauthenticated writes are refused.
    let body = list("2026-12-20.1", 3);
    let r = request(
        ts.addr,
        "PUT",
        "/api/v1/speedcams",
        &[GZ, ("X-Camweb", "1")],
        Some(&body),
    );
    assert_eq!(r.status, 401, "{}", r.text());

    let r = ts.signed(&signer, "PUT", "/api/v1/speedcams", Some(&body), &[GZ]);
    assert_eq!(r.status, 200, "{}", r.text());
    let sum = r.json();
    assert_eq!(sum["version"], "2026-12-20.1");
    assert_eq!(sum["count"], 3);
    assert_eq!(sum["sources"][0]["attribution"], "netbus.in");
    let r = ts.signed(&signer, "GET", "/api/v1/speedcams", None, &[]);
    assert_eq!(r.json(), sum);
    let file = ts.dir.path().join("data/speedcams/speedcams.bin");
    assert!(file.is_file());

    // Wrong content type.
    let r = ts.signed(
        &signer,
        "PUT",
        "/api/v1/speedcams",
        Some(&body),
        &[("Content-Type", "application/json")],
    );
    assert_eq!(r.status, 400, "{}", r.text());

    // A bad camera: 400 bad_speedcams with the reason; the stored list stays.
    let bad = gz(String::from_utf8(
        flate2::read::GzDecoder::new(&list("v2", 2)[..])
            .bytes_all()
            .unwrap(),
    )
    .unwrap()
    .replace("\"c1\"", "\"c0\"")
    .as_bytes());
    let r = ts.signed(&signer, "PUT", "/api/v1/speedcams", Some(&bad), &[GZ]);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "bad_speedcams");
    assert_eq!(r.json()["error"]["details"]["reason"], "duplicate id c0");
    let r = ts.signed(&signer, "GET", "/api/v1/speedcams", None, &[]);
    assert_eq!(r.json()["version"], "2026-12-20.1");

    // Over 2 MiB gzipped.
    let big = vec![0u8; (2 << 20) + 1];
    let r = ts.signed(&signer, "PUT", "/api/v1/speedcams", Some(&big), &[GZ]);
    assert_eq!(r.status, 413, "{}", r.text());

    // A newer list replaces it.
    let r = ts.signed(
        &signer,
        "PUT",
        "/api/v1/speedcams",
        Some(&list("v3", 5)),
        &[GZ],
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["count"], 5);

    // Factory reset removes it.
    camweb::v1::control::factory_reset(&ts.state.v1, "");
    assert!(!file.exists());
}

trait BytesAll {
    fn bytes_all(self) -> std::io::Result<Vec<u8>>;
}

impl<R: std::io::Read> BytesAll for R {
    fn bytes_all(mut self) -> std::io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.read_to_end(&mut v)?;
        Ok(v)
    }
}

#[test]
fn voice_pack_and_settings() {
    let ts = test_server();
    let phone = ts.pair("Pixel");
    let signer = ts.signer(&phone.kid, phone.key);

    let r = ts.signed(&signer, "GET", "/api/v1/speedcams/voice", None, &[]);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["active"], Value::Null);
    assert_eq!(
        r.json()["required"].as_array().unwrap().len(),
        VOICE_CLIPS.len()
    );

    let clip = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../voice/clips/en/digit_2.wav"
    ))
    .unwrap();
    let clips: Vec<(String, Vec<u8>)> = VOICE_CLIPS
        .iter()
        .map(|id| (id.to_string(), clip.clone()))
        .collect();
    let pack = voicepack::build_with("en", "Test", "test", &clips, VOICE_CLIPS).unwrap();
    let r = ts.signed(
        &signer,
        "PUT",
        "/api/v1/speedcams/voice",
        Some(&pack),
        &[("Content-Type", "application/octet-stream")],
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["active"]["id"], voicepack::sha256_hex(&pack));
    let r = ts.signed(
        &signer,
        "PUT",
        "/api/v1/speedcams/voice",
        Some(b"DTTVOX01junk"),
        &[("Content-Type", "application/octet-stream")],
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "bad_voice_pack");

    // Settings: in the schema with their defaults, patched atomically with the others.
    let r = ts.signed(&signer, "GET", "/api/v1/settings", None, &[]);
    let s = r.json();
    assert_eq!(s["values"]["speedcam_alerts"], "ON");
    assert_eq!(s["values"]["speedcam_volume"], "70");
    assert_eq!(s["values"]["speedcam_types"], "ALL");
    assert_eq!(s["values"]["speedcam_speak_when_speaker_off"], "OFF");
    let speak = s["schema"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "speedcam_speak_when_speaker_off")
        .expect("in the schema");
    assert_eq!(speak["group"], "Speed cameras");
    assert_eq!(speak["type"], "enum");
    assert_eq!(speak["apply"], "live");
    assert_eq!(
        speak["options"],
        json!([{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}])
    );
    assert!(
        s["schema"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "speedcam_volume" && e["group"] == "Speed cameras")
    );
    let patch = |v: Value| {
        let b = serde_json::to_vec(&json!({ "values": v })).unwrap();
        ts.signed(
            &signer,
            "PATCH",
            "/api/v1/settings",
            Some(&b),
            &[("Content-Type", "application/json")],
        )
    };
    let r = patch(json!({"speedcam_volume": "35", "speedcam_alerts": "OFF"}));
    assert_eq!(r.status, 400, "{}", r.text());
    let r = patch(json!({"speedcam_volume": "40", "speedcam_types": "NO_MOBILE"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["applied"]["speedcam_volume"], "live");
    let file = ts.dir.path().join("data/speedcams/settings.json");
    let on_disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        on_disk,
        json!({"alerts": true, "volume": 40, "types": "NO_MOBILE", "speak_when_speaker_off": false,
               "overspeed": true, "overspeed_tolerance": 5, "rest_min": 0})
    );
    // Speak with the speaker off: ON/OFF only, stored for speedcamd, shown back.
    let r = patch(json!({"speedcam_speak_when_speaker_off": "true"}));
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(
        r.json()["error"]["details"]["errors"][0]["id"],
        "speedcam_speak_when_speaker_off"
    );
    let r = patch(json!({"speedcam_speak_when_speaker_off": "ON"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.json()["applied"]["speedcam_speak_when_speaker_off"],
        "live"
    );
    let on_disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(on_disk["speak_when_speaker_off"], true);
    assert_eq!(on_disk["volume"], 40, "the other settings unchanged");
    let s = ts
        .signed(&signer, "GET", "/api/v1/settings", None, &[])
        .json();
    assert_eq!(s["values"]["speedcam_speak_when_speaker_off"], "ON");
    let r = patch(json!({"speedcam_overspeed_tolerance": "10", "speedcam_rest_reminder": "90"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["applied"]["speedcam_rest_reminder"], "live");
    let r = patch(json!({"speedcam_rest_reminder": "95"}));
    assert_eq!(r.status, 400, "{}", r.text());
    let s = ts
        .signed(&signer, "GET", "/api/v1/settings", None, &[])
        .json();
    assert_eq!(s["values"]["speedcam_overspeed"], "ON", "on by default");
    assert_eq!(s["values"]["speedcam_overspeed_tolerance"], "10");
    assert_eq!(s["values"]["speedcam_rest_reminder"], "90");
    let r = patch(json!({"speedcam_speak_when_speaker_off": "OFF"}));
    assert_eq!(r.status, 200, "{}", r.text());
    let on_disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(on_disk["speak_when_speaker_off"], false);
}
