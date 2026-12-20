//! The Two dots screens with the boards' own sample values (18:44, 47 km/h, `482 913`), for
//! checking the layouts against the design pixel for pixel (`shell-sim --dots-gallery DIR`).
//! Simulator only. These values are design data: the camera shows only what it measures, and
//! hides what has no source yet (README "Two dots").

use std::io;
use std::path::{Path, PathBuf};

use crate::dots::{self, Band, BandGround, Cam, Column, Lead, Right};
use crate::gfx::{Canvas, H, PixelFormat, Rgba, W};
use crate::widget::{Compositor, Widget};

/// One gallery screen: board name, widgets and background.
pub struct Entry {
    /// The board's name (`Dots-Stopped` → `Stopped`).
    pub name: &'static str,
    /// Widgets.
    pub widgets: Vec<Widget>,
    /// Background (`CLEAR` where the video layer shows).
    pub bg: Rgba,
}

fn hm(h: &str, m: &str) -> Option<(String, String)> {
    Some((h.into(), m.into()))
}

const R: Cam = Cam::Recording;

fn trip() -> dots::Trip {
    // 18:03 to 18:44, one moment saved at 18:42 (camera local time as Unix seconds).
    let day = 1_797_465_600; // 2026-12-17 00:00
    let at = |h: i64, m: i64, s: i64| day + h * 3600 + m * 60 + s;
    dots::Trip {
        line: Some("41 min · 18.4 km · 1 saved".into()),
        start: Some(("18:03".into(), at(18, 3, 0))),
        now: at(18, 44, 0),
        saved: vec![at(18, 42, 5)],
        last_label: Some("IMPACT 0.9 g · 18:42".into()),
    }
}

/// Every board, in the order of the design canvas.
pub fn entries() -> Vec<Entry> {
    let c = hm("18", "44");
    let black = dots::GROUND;
    let clear = Rgba::CLEAR;
    let mut v = Vec::new();
    let mut add = |name, widgets, bg| v.push(Entry { name, widgets, bg });

    add(
        "StartCheck",
        dots::start_check(&dots::StartCheck {
            clock: hm("18", "03"),
            cams: [R, R],
            title: "READY".into(),
            date: Some("17 DEC".into()),
            front: "2160p · recording".into(),
            rear: "1080p · recording".into(),
            rows: vec![
                dots::CheckRow {
                    label: "CARD".into(),
                    value: "62% · loops after 9 h 40 m".into(),
                },
                dots::CheckRow {
                    label: "GPS".into(),
                    value: "9 sats · fix · time synced".into(),
                },
                dots::CheckRow {
                    label: "PARKING".into(),
                    value: "Ready · buffered · cut-off 12.0 V".into(),
                },
            ],
            footer: "While moving, any key saves the moment.".into(),
        }),
        black,
    );
    add(
        "Moving",
        dots::clock_view(&dots::ClockView {
            clock: c.clone(),
            cams: [R, R],
            night: false,
            note: None,
            keys: None,
        }),
        black,
    );
    add(
        "MovingNight",
        dots::clock_view(&dots::ClockView {
            clock: c.clone(),
            cams: [Cam::Lowered, Cam::Lowered],
            night: true,
            note: Some(("REAR LOWERED TO 720p · HOT 79°".into(), dots::HEAT)),
            keys: None,
        }),
        black,
    );
    add(
        "DriveSpeed",
        dots::speed_view(&dots::SpeedView {
            clock: c.clone(),
            cams: [R, R],
            speed: Some("47".into()),
            unit: "KM/H".into(),
            note: None,
            keys: None,
        }),
        black,
    );
    add(
        "DriveLive",
        dots::live_view(&dots::LiveView {
            clock: c.clone(),
            cams: [R, R],
            speed: Some(("47".into(), "KM/H".into())),
            rear: true,
            keys: None,
        }),
        clear,
    );
    let stopped_keys = [
        dots::key("PHOTO", None),
        dots::key("SAVE", Some("this moment")),
        dots::key("MIC", Some("on")),
        dots::key("MENU", None),
    ];
    add(
        "Stopped",
        dots::stopped(&dots::Stopped {
            note: None,
            clock: c.clone(),
            cams: [R, R],
            card: Some("62%".into()),
            heat: Some("41°".into()),
            trip: trip(),
            live: false,
            rear: false,
            keys: stopped_keys.clone(),
        }),
        black,
    );
    add(
        "StoppedNoLive",
        dots::stopped(&dots::Stopped {
            note: Some(("RECORDING · NO LIVE PICTURE".into(), dots::WORDS)),
            clock: c.clone(),
            cams: [R, R],
            card: Some("62%".into()),
            heat: Some("41°".into()),
            trip: trip(),
            live: false,
            rear: false,
            keys: stopped_keys.clone(),
        }),
        black,
    );
    add(
        "StoppedLive",
        dots::stopped(&dots::Stopped {
            note: None,
            clock: c.clone(),
            cams: [R, R],
            card: Some("62%".into()),
            heat: Some("41°".into()),
            trip: trip(),
            live: true,
            rear: true,
            keys: stopped_keys,
        }),
        clear,
    );
    add(
        "Saved",
        dots::saved(&dots::Saved {
            clock: c.clone(),
            cams: [R, R],
            line: "18:44 · the last 30 s".into(),
            body: "Locked on the card. Recording goes on.".into(),
        }),
        dots::WORDS,
    );
    add(
        "Review",
        dots::review(&dots::Review {
            clock: c.clone(),
            cams: [R, R],
            title: "SAVED 18:42 · IMPACT 0.9 g · 47 km/h".into(),
            clip: (786, 15),
            pos: 790,
            keys: [
                dots::key("EARLIER", Some("3 last night")),
                dots::key_tone("LATER", Some("none"), dots::Tone::Off),
                dots::key("SHARE", Some("by QR")),
                dots::key_tone("BACK", None, dots::Tone::Back),
            ],
        }),
        clear,
    );
    add(
        "Share",
        dots::page(&dots::Page {
            band: Band::new(&c, [R, R], BandGround::Ruled)
                .crumb("REVIEW › SHARE THIS CLIP")
                .right(Right::Big("CLOSES IN 5:00".into(), dots::WORDS)),
            lead: Lead::Qr {
                payload: "http://192.168.0.1/s/7Hq2".into(),
                headline: "SCAN TO GET IT".into(),
            },
            line: Some("18:42 · impact 0.9 g · front + rear".into()),
            body: vec![
                "Any phone. No app, no account.".into(),
                "This clip only, straight from the camera.".into(),
            ],
            keys: [
                None,
                None,
                None,
                dots::key_tone("DONE", None, dots::Tone::Quiet),
            ],
        }),
        black,
    );
    add(
        "Parked",
        dots::parked(&dots::Parked {
            clock: c.clone(),
            cams: [R, R],
            right: Some("GUARD ON IN 10 s".into()),
            trip: trip(),
            guard_line: Some("Parking guard: ready · buffered · cut-off 12.0 V".into()),
            keys: [
                dots::key("REVIEW", Some("1 saved")),
                None,
                dots::key("GUARD", Some("on")),
                dots::key("MENU", None),
            ],
        }),
        black,
    );
    add(
        "Heat",
        dots::heat(&dots::Heat {
            clock: c.clone(),
            cams: [Cam::Lowered, Cam::Lowered],
            right: Some("HEAT STEPS FROM 70° · OFF AT 85°".into()),
            word: "HOT 79°".into(),
            line: "Rear camera lowered to 720p".into(),
            // The board's ladder, for comparison only: its last step (pausing the rear camera)
            // is never offered on the camera (D18).
            steps: ["SCREEN", "BITRATE", "REAR 720p", "PAUSE REAR"]
                .iter()
                .enumerate()
                .map(|(i, s)| dots::HeatStep {
                    label: s.to_string(),
                    taken: i < 3,
                })
                .collect(),
        }),
        dots::HEAT,
    );
    add(
        "Overheat",
        dots::hazard(&dots::Hazard {
            clock: c.clone(),
            cams: [Cam::Lowered, Cam::Off],
            word: "TOO HOT 85°".into(),
            hot: true,
            reason: "Switching off to protect itself.".into(),
            body: vec![
                "The last clip is saved.".into(),
                "Let it cool down, then start it again.".into(),
            ],
        }),
        black,
    );
    add(
        "NotRecording",
        dots::hazard(&dots::Hazard {
            clock: c.clone(),
            cams: [Cam::Off, Cam::Off],
            word: "NOT RECORDING".into(),
            hot: false,
            reason: "Card error".into(),
            body: vec![
                "Nothing is being saved.".into(),
                "Stop when safe, then press any key.".into(),
            ],
        }),
        black,
    );
    add(
        "TestRunning",
        dots::hazard(&dots::Hazard {
            clock: c.clone(),
            cams: [Cam::Off, Cam::Off],
            word: "TEST RUNNING".into(),
            hot: false,
            reason: "Recording paused".into(),
            body: vec![
                "recorderd bench run · 45 s ago".into(),
                "Camera up 12 min · it is not stuck".into(),
            ],
        }),
        black,
    );
    let mut w = Vec::new();
    dots::columns(
        &mut w,
        &Band::new(&c, [R, R], BandGround::Ruled).crumb("MENU"),
        &[
            dots::column(
                "CAMERA",
                &["Front 2160p", "Rear 1080p", "Clip 1 min", "Mic on"],
            ),
            dots::column("PHONE", &["Pair a phone", "Wi-Fi on", "Home sync on"]),
            dots::column(
                "DEVICE",
                &["Card 62%", "Heat 41°", "GPS 9 sats", "Update ready"],
            ),
            dots::back("CLOSE"),
        ],
    );
    add("Menu", w, black);
    let value = |word: &str, v: &str| {
        Some(Column {
            word: word.into(),
            body: dots::Body::Value(v.into()),
            tone: dots::Tone::Active,
            chosen: None,
            status: None,
        })
    };
    let mut w = Vec::new();
    dots::columns(
        &mut w,
        &Band::new(&c, [R, R], BandGround::Ruled).crumb("MENU › CAMERA"),
        &[
            value("FRONT", "2160p"),
            value("REAR", "1080p"),
            dots::column("MORE", &["Clip length", "Microphone", "Parking"]),
            dots::back("BACK"),
        ],
    );
    add("MenuCamera", w, black);
    let mut w = Vec::new();
    let mut chosen = dots::column("2160p", &["Most detail", "Loops after", "9 h 40 m"]);
    if let Some(col) = chosen.as_mut() {
        col.chosen = Some("IN USE".into());
    }
    dots::columns(
        &mut w,
        &Band::new(&c, [R, R], BandGround::Ruled).crumb("CAMERA › FRONT CAMERA"),
        &[
            dots::column("1080p", &["Longest loop"]),
            dots::column("1440p", &["In between"]),
            chosen,
            dots::back("BACK"),
        ],
    );
    add("Setting", w, black);
    add(
        "Pair",
        dots::page(&dots::Page {
            band: Band::new(&c, [R, R], BandGround::Ruled)
                .crumb("PHONE › PAIR A PHONE")
                .right(Right::Big("CLOSES IN 2:00".into(), dots::WORDS)),
            lead: Lead::Code("482 913".into()),
            line: Some("Type this code in the DTT app.".into()),
            body: vec!["Wi-Fi DTT-A800S-7F2C".into()],
            keys: [
                None,
                None,
                None,
                dots::key_tone("CANCEL", None, dots::Tone::Quiet),
            ],
        }),
        black,
    );
    add(
        "Aim",
        dots::aim(&dots::Aim {
            clock: c,
            cams: [R, R],
            tilt: Some("LEFT SIDE 2° LOW".into()),
            keys: [
                dots::key("FRONT", Some("showing")),
                dots::key("REAR", None),
                None,
                dots::key_tone("DONE", None, dots::Tone::Back),
            ],
        }),
        clear,
    );
    v
}

/// Writes every gallery screen into `dir` as `<Board>.png`: the overlay as the panel's ARGB4444
/// frame buffer holds it, with its alpha (to lay over the board's picture of the video layer).
pub fn write_all(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let mut out = Vec::new();
    for e in entries() {
        let mut c = Canvas::new(W, H);
        Compositor::default().compose(&mut c, e.bg, e.widgets, true);
        let f = PixelFormat::Argb4444;
        let mut fb = vec![0u8; (W * H * 2) as usize];
        f.convert(&c, crate::gfx::Rect::screen(), &mut fb, (W * 2) as usize);
        let mut rgba = vec![0u8; (W * H * 4) as usize];
        for i in 0..(W * H) as usize {
            rgba[i * 4..i * 4 + 4].copy_from_slice(&f.read(&fb[i * 2..i * 2 + 2]));
        }
        let p = dir.join(format!("{}.png", e.name));
        let file = std::fs::File::create(&p)?;
        let mut enc = png::Encoder::new(io::BufWriter::new(file), W as u32, H as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(io::Error::other)?;
        w.write_image_data(&rgba).map_err(io::Error::other)?;
        out.push(p);
    }
    Ok(out)
}
