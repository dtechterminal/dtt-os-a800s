//! The phone's Library and Performance paths on a card that recorderd recorded: recorderd's own
//! engine runs on simulated hardware (ffmpeg-made H.265 and AAC) and writes its real layout and
//! names (fragmented MP4 front, rear and front low-res per set, `.s_`/`.t_`/`.h_` companions,
//! impact and marked sets renamed to `Event/EV…`). camweb then serves that card to a paired
//! phone through dtt-core's client, as the app uses it:
//!
//! - the listing (ids, categories, both cameras, low-res companion, thumbnail flag, length of
//!   the fragmented clips, reason `gsensor`/`marked`);
//! - thumbnails, ranged downloads and whole downloads that ffprobe decodes;
//! - the fragment index, and a clip put together from parts fetched in any order;
//! - a Performance result saved as perfd on demand saves it (no `clips`), after the clip lock
//!   renamed its set: the result lists the clip it overlaps under its new id, and that clip
//!   downloads and plays.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command as Proc;
use std::sync::OnceLock;

use common::{Opts, have_ffprobe, need_ffmpeg, test_server_opts};
use dtt_core::client::FilesQuery;
use dtt_core::performance::{ResultDetail, ResultSummary};
use recorderd::engine::{Command, Engine};
use recorderd::hal::sim::VideoSpec;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::simulation::SimSpec;

/// The card, recorded once for all tests in this file: 130 s from 2026-12-18 09:00:00 (camera
/// clock), an impact at 30 s, and the lock perfd asks for after a test (`mark` 30 s either
/// side, as recorderd's line command does) at 90 s.
fn card() -> &'static Path {
    static CARD: OnceLock<PathBuf> = OnceLock::new();
    CARD.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "recorderd-card-{}",
            dtt_core::encoding::random_id()
        ));
        let (sd, data) = (dir.join("sd"), dir.join("data"));
        let media = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recorderd-media");
        let mut spec = SimSpec::small(&media, 130);
        let v = |w, h, pattern: &str| VideoSpec {
            width: w,
            height: h,
            fps: 30,
            seconds: 4,
            pattern: pattern.into(),
        };
        spec.front = v(640, 360, "testsrc2");
        spec.front_low = Some(v(320, 180, "testsrc2"));
        spec.rear = Some(v(640, 360, "testsrc"));
        spec.impacts = vec![(30_000_000, 3.0)];
        let env = recorderd::simulation::build(&spec, &sd, &data).expect("simulation");
        let mut engine = env.engine;
        let hooks: Vec<Hook> = vec![(
            90_000_000,
            Box::new(|e: &mut Engine| {
                let r = e.command(Command::Mark {
                    at: None,
                    pre_s: 30,
                    post_s: 30,
                    by: Some("shell".into()),
                });
                assert_eq!(r["ok"], true, "{r}");
            }),
        )];
        let (_tx, rx) = queue();
        run_merged(
            &mut engine,
            &env.clock,
            env.sources,
            &rx,
            SimOptions {
                hooks,
                ..Default::default()
            },
        )
        .expect("recording");
        engine.shutdown();
        // Recorded an hour ago: a file written in the last seconds could still grow, and the
        // listing leaves its length out.
        let closed = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for cat in ["Normal", "Event"] {
            for cam in ["Front", "Back", ".s_Front"] {
                for f in std::fs::read_dir(sd.join(cat).join(cam)).expect("clips") {
                    std::fs::File::options()
                        .write(true)
                        .open(f.expect("clip").path())
                        .and_then(|f| f.set_modified(closed))
                        .expect("date");
                }
            }
        }
        sd
    })
}

/// A result as perfd on demand saves it: no `clips` (it writes no sidecars), the camera-clock
/// start in `local_time`, and the fixes from 2 s before the start.
fn save_result(sd: &Path, id: &str, local_time: &str, t0: f64, time_s: f64) {
    let detail = ResultDetail {
        summary: ResultSummary {
            id: id.into(),
            kind: "accel".into(),
            started_at: dtt_core::time::format_rfc3339(t0 as i64),
            local_time: Some(local_time.into()),
            time_s: Some(time_s),
            quality: "good".into(),
            ..ResultSummary::default()
        },
        ..ResultDetail::default()
    };
    let rows: Vec<perf::engine::Row> = (0..=((time_s + 2.0) * 10.0) as i32)
        .map(|i| perf::engine::Row {
            t: t0 - 2.0 + f64::from(i) * 0.1,
            valid: true,
            speed_mps: f64::from(i) * 0.3,
            ..perf::engine::Row::default()
        })
        .collect();
    perf::store::Store::new(sd)
        .save(&detail, t0, &rows)
        .expect("save result");
}

fn server() -> Option<common::TestServer> {
    if !need_ffmpeg() {
        return None;
    }
    let dir = common::TempDir::new();
    let opts = Opts {
        sd: Some(card().to_path_buf()),
        // As on the camera: perfd on demand (performance, no telemetry). Results are read from
        // the card, so no perfd needs to run.
        perfd: Some(camweb::v1::performance::PerfdCfg {
            socket: dir.path().join("perfd.sock"),
            mock_speed: None,
            supervisor: Some(dir.path().join("supervisor.sock")),
        }),
        ..Opts::default()
    };
    let ts = test_server_opts(opts);
    // Keep the temp dir with the server.
    std::mem::forget(dir);
    Some(ts)
}

fn ffprobe_frames(path: &Path) -> u64 {
    let out = Proc::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "ffprobe {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut f = text.trim().split(',');
    assert_eq!(f.next(), Some("hevc"), "{text}");
    f.next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

#[test]
fn library_lists_recorderd_clips_with_thumbnails_lengths_and_reasons() {
    let Some(ts) = server() else { return };
    let phone = ts.pair("phone");
    let c = &phone.client;
    let query = FilesQuery {
        limit: Some(200),
        ..FilesQuery::default()
    };
    let page = common::files_with_lengths(c, &query, 3);
    let ids: Vec<&str> = page.items.iter().map(|i| i.id.as_str()).collect();
    // Newest first; the impact set and the locked set are Event clips with recorderd's EV code.
    assert_eq!(
        ids,
        [
            "Normal/NO20261218-090200-000003",
            "Event/EV20261218-090100-000002",
            "Event/EV20261218-090000-000001",
        ],
        "{page:#?}"
    );
    for item in &page.items {
        let cams: Vec<&str> = item.files.iter().map(|f| f.camera.as_str()).collect();
        assert_eq!(cams, ["front", "rear"], "{}", item.id);
        let (cat, base) = item.id.split_once('/').unwrap();
        let front = &item.files[0];
        assert_eq!(front.path, format!("{cat}/Front/{base}F.mp4"));
        assert_eq!(
            front.low_res_path.as_deref(),
            Some(format!("{cat}/.s_Front/{base}F.mp4").as_str())
        );
        assert_eq!(item.files[1].path, format!("{cat}/Back/{base}B.mp4"));
        assert!(item.files.iter().all(|f| f.thumb == Some(true)), "{item:?}");
        // Fragmented MP4: the length comes from the fragments (mvhd says 0).
        let d = item.duration_s.expect("duration");
        let want = if item.index == 3 { 10.0 } else { 60.0 };
        assert!((d - want).abs() < 1.0, "{} {d}", item.id);
    }
    let reason = |i: usize| page.items[i].reason.as_deref();
    assert_eq!(reason(1), Some("marked"));
    assert_eq!(reason(2), Some("gsensor"));
    assert_eq!(reason(0), None);
    assert!(page.items[1].protected == Some(true) && page.items[1].hashed == Some(true));

    // A category filter, as the Library's Events chip asks.
    let ev = c
        .files(&FilesQuery {
            category: Some("Event".into()),
            ..FilesQuery::default()
        })
        .unwrap();
    assert_eq!(ev.items.len(), 2);
}

#[test]
fn thumbnails_and_downloads_of_recorderd_clips_play() {
    let Some(ts) = server() else { return };
    if !have_ffprobe() {
        return;
    }
    let phone = ts.pair("phone");
    let c = &phone.client;
    let page = c.files(&FilesQuery::default()).unwrap();
    let clip = page
        .items
        .iter()
        .find(|i| i.id == "Event/EV20261218-090100-000002")
        .expect("locked clip listed");
    for f in &clip.files {
        let t = c.thumbnail(&f.path, None).unwrap().expect("thumbnail");
        assert_eq!(&t.jpeg[..2], &[0xff, 0xd8], "{}", f.path);
    }
    // The first bytes, as a player's first range request: recorderd's init segment.
    let mut head = Vec::new();
    let info = c
        .download(&clip.files[0].path, Some((0, Some(1023))), None, &mut head)
        .unwrap();
    assert_eq!(info.status, 206);
    assert_eq!(head.len(), 1024);
    assert_eq!(&head[4..8], b"ftyp");
    assert_eq!(&head[8..12], b"iso5", "recorderd's own brand");
    // Every file of the set (front, rear, front low-res) downloads whole and decodes.
    let dir = common::TempDir::new();
    let mut paths: Vec<String> = clip.files.iter().map(|f| f.path.clone()).collect();
    paths.push(clip.files[0].low_res_path.clone().expect("low-res"));
    for p in &paths {
        let dest = dir.path().join(p.replace('/', "_"));
        let out = c
            .download_file(p, &dest, false, None, &mut |_| true)
            .unwrap();
        assert!(!out.cancelled);
        let on_card = std::fs::metadata(card().join(p)).unwrap().len();
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), on_card, "{p}");
        // 60 s at 30 fps.
        let frames = ffprobe_frames(&dest);
        assert!((1700..=1830).contains(&frames), "{p}: {frames} frames");
    }
}

/// The index says what recorderd's own reader finds in the file, and the parts it names, fetched
/// last first as after a seek, make the clip that is on the card.
#[test]
fn a_clip_put_together_from_its_index_plays() {
    let Some(ts) = server() else { return };
    let phone = ts.pair("phone");
    let c = &phone.client;
    let base = "EV20261218-090100-000002";
    for path in [
        format!("Event/Front/{base}F.mp4"),
        format!("Event/Back/{base}B.mp4"),
        format!("Event/.s_Front/{base}F.mp4"),
    ] {
        let want = std::fs::read(card().join(&path)).unwrap();
        let ix = c.clip_index(&path).expect("index");
        let l = recorderd::mp4::parse::scan(&mut std::io::Cursor::new(&want)).unwrap();
        let video = l.tracks.iter().find(|t| &t.handler == b"vide").unwrap();
        assert_eq!(
            (ix.size, ix.init_size, ix.track_id, ix.timescale),
            (l.file_len, l.init_len, video.id, video.timescale)
        );
        assert_eq!(ix.fragments.len(), l.fragments.len());
        for (f, s) in ix.fragments.iter().zip(&l.fragments) {
            let t = s
                .moof
                .trafs
                .iter()
                .find(|t| t.track_id == video.id)
                .unwrap();
            let mut at = 0;
            let key = t.samples.iter().find_map(|s| {
                let key = (s.flags & 0x1_0000 == 0).then_some(at);
                at += u64::from(s.duration);
                key
            });
            assert_eq!(
                (f.offset, f.size, f.start, f.duration, f.key),
                (s.offset, s.len, t.base_decode_time, t.duration(), key)
            );
        }
        assert_eq!(ix.fragments[0].key, Some(0));

        let dir = common::TempDir::new();
        let dest = dir.path().join("clip.mp4");
        let etag = ix.etag.as_deref().expect("a closed clip");
        let mut parts: Vec<(u64, u64)> = ix
            .fragments
            .chunks(20)
            .map(|c| (c[0].offset, c[c.len() - 1].offset + c[c.len() - 1].size - 1))
            .collect();
        parts.push((0, ix.init_size - 1));
        for (start, end) in parts.into_iter().rev() {
            let info = c
                .download_range_to_file(&path, &dest, start, Some(end), Some(etag), &mut |_| true)
                .expect("part");
            assert_eq!(
                (info.status, info.start, info.bytes_written),
                (206, start, end - start + 1)
            );
            assert_eq!(info.etag.as_deref(), Some(etag));
        }
        assert!(std::fs::read(&dest).unwrap() == want, "{path}");
    }
}

#[test]
fn a_performance_result_lists_its_locked_clip_and_the_clip_plays() {
    let Some(ts) = server() else { return };
    let phone = ts.pair("phone");
    let c = &phone.client;
    // A 0–100 run at 09:01:25 camera clock (in the set from 09:01:00, which the lock made EV).
    let t0 = 1_797_584_485.3;
    save_result(card(), "20261218-090125-a", "2026-12-18T09:01:25", t0, 6.2);
    let d = c.performance_result("20261218-090125-a", None).unwrap();
    assert_eq!(d.summary.clips.len(), 1, "{:?}", d.summary.clips);
    let r = &d.summary.clips[0];
    assert_eq!(r.clip_id, "Event/EV20261218-090100-000002");
    // From the 2 s lead-in (09:01:23.5 ± 0.5 s) to the end (09:01:31.7).
    assert!((r.clip_from_s - 23.5).abs() <= 0.6, "{r:?}");
    assert!((r.clip_to_s - 31.7).abs() <= 0.6, "{r:?}");
    assert!((r.result_from_s + 2.0).abs() < 0.01, "{r:?}");
    // The id is the Library's, so the Viewer finds it, and its front file downloads.
    let page = c.files(&FilesQuery::default()).unwrap();
    let clip = page
        .items
        .iter()
        .find(|i| i.id == r.clip_id)
        .expect("in the listing");
    let mut head = Vec::new();
    c.download(&clip.files[0].path, Some((0, Some(63))), None, &mut head)
        .unwrap();
    assert_eq!(&head[4..8], b"ftyp");

    // A run across the boundary into the last set lists both clips, in order.
    save_result(
        card(),
        "20261218-090157-a",
        "2026-12-18T09:01:57",
        t0 + 32.0,
        5.0,
    );
    let d = c.performance_result("20261218-090157-a", None).unwrap();
    let ids: Vec<&str> = d.summary.clips.iter().map(|c| c.clip_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "Event/EV20261218-090100-000002",
            "Normal/NO20261218-090200-000003"
        ]
    );
    // A result from before anything on the card overlaps nothing.
    save_result(
        card(),
        "20261218-085000-a",
        "2026-12-18T08:50:00",
        t0 - 685.0,
        5.0,
    );
    let d = c.performance_result("20261218-085000-a", None).unwrap();
    assert!(d.summary.clips.is_empty(), "{:?}", d.summary.clips);
}
