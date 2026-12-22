//! *Forget all* on the camera's screen and *Factory reset* change the Wi-Fi password: camweb
//! against netd itself (on netd's simulated camera, behind its real socket), and against a netd
//! that is down, refuses, says nothing or loses its answer. The keys go in every case, the
//! answer says whether the password changed, and the QR code always has hostapd's password.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::{Opts, TempDir, TestServer, get, need_ffmpeg, test_server_opts};
use dtt_core::client::{ActionResult, CameraAction, ClientError};
use dtt_core::pairing_qr::PairingQr;
use netd::daemon::{Config, Netd};
use netd::fake::FakeSys;
use netd::state::Mode;
use serde_json::{Value, json};

const STATE: &str = "/data/netd/state.json";

/// netd on a simulated camera whose hostapd and network tools work.
struct Cam {
    sys: Arc<FakeSys>,
    netd: Arc<Netd>,
    socket: PathBuf,
    _dir: TempDir,
}

fn camera_netd() -> Cam {
    let sys = Arc::new(FakeSys::new());
    sys.put("/sys/class/net/wlan0/address", "00:00:5e:00:53:2c\n");
    sys.on_ok("/sbin/ip", "");
    let cfg = Config {
        // One interface for the hotspot and the home network: only one of them at a time.
        home_iface: "wlan0".into(),
        ..Config::default()
    };
    let netd = Arc::new(Netd::new(sys.clone(), cfg).expect("netd"));
    netd.start();
    let dir = TempDir::new();
    let socket = dir.path().join("netd.sock");
    let l = netd::ipc::bind(&socket, 0o600).expect("bind");
    let n = netd.clone();
    std::thread::spawn(move || netd::ipc::serve(n, l, Arc::new(AtomicBool::new(false))));
    Cam {
        sys,
        netd,
        socket,
        _dir: dir,
    }
}

impl Cam {
    /// The passphrase hostapd runs with now.
    fn on_air(&self) -> String {
        self.sys
            .get_string("/run/netd/hostapd.conf")
            .expect("hostapd.conf")
            .lines()
            .find_map(|l| l.strip_prefix("wpa_passphrase=").map(str::to_owned))
            .expect("a passphrase")
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&self.sys.get(STATE).expect("state")).expect("json")
    }

    /// `s` seconds later.
    fn later(&self, s: u64) {
        self.sys.advance(s);
        self.netd.tick();
    }
}

fn server(netd: &Path) -> TestServer {
    test_server_opts(Opts {
        netd: Some(netd.to_owned()),
        ..Opts::default()
    })
}

/// The passphrase in the QR code of a pairing window opened now.
fn qr_passphrase(ts: &TestServer) -> String {
    let o = camweb::ctl::command(&ts.state.v1, "pair-open");
    camweb::ctl::command(&ts.state.v1, "pair-close");
    let qr = PairingQr::parse(o["qr"].as_str().expect("QR payload")).expect("QR parses");
    assert_eq!(o["passphrase"], qr.passphrase.as_str());
    qr.passphrase.to_string()
}

fn forget_all(ts: &TestServer) -> Value {
    camweb::ctl::command(&ts.state.v1, "forget-all")
}

fn is_revoked(r: Result<impl std::fmt::Debug, ClientError>) -> bool {
    matches!(r, Err(ClientError::Api { ref code, .. }) if code == "unknown_key")
}

/// Reads the events until the camera closes the socket; the close code.
fn close_code(ws: &mut dtt_core::client::EventSocket) -> u16 {
    loop {
        match ws.next_message() {
            Ok(_) => {}
            Err(ClientError::Closed { code, .. }) => return code,
            Err(e) => panic!("{e:?}"),
        }
    }
}

#[test]
fn forget_all_changes_the_password_and_the_phone_pairs_again() {
    if !need_ffmpeg() {
        return;
    }
    let cam = camera_netd();
    let ts = server(&cam.socket);
    let old = cam.on_air();
    assert_eq!(qr_passphrase(&ts), old, "the QR code has hostapd's");
    let p = ts.pair("phone");

    assert_eq!(
        forget_all(&ts),
        json!({"ok": true, "revoked": 1, "rotated": true})
    );
    assert!(is_revoked(p.client.status()));
    let new = cam.saved()["passphrase"]
        .as_str()
        .expect("saved")
        .to_owned();
    assert_ne!(new, old);
    assert_eq!(
        qr_passphrase(&ts),
        new,
        "the QR code has the new one at once"
    );
    assert_eq!(cam.on_air(), old, "phones still get their goodbye");
    cam.later(2);
    assert_eq!(cam.on_air(), new);

    // The QR code is the way back in, and what the phone stores is the new password.
    let o = camweb::ctl::command(&ts.state.v1, "pair-open");
    let c = ts.client();
    let r = c.pair_qr(o["qr"].as_str().expect("qr"), "phone", "phone");
    assert_eq!(r.expect("pairs").bundle.passphrase, new);
    camweb::ctl::command(&ts.state.v1, "pair-close");
    let p = ts.pair("again");
    p.client.status().expect("paired again");
    // The app's own rotation (`network`) is netd's too.
    let r = p.client.rotate_hotspot_passphrase().expect("rotates");
    assert_eq!(cam.saved()["passphrase"], r.passphrase.as_str());

    // Twice in a row: another password, and nothing is stuck.
    assert_eq!(forget_all(&ts)["rotated"], true);
    assert_eq!(
        forget_all(&ts),
        json!({"ok": true, "revoked": 0, "rotated": true})
    );
    cam.later(2);
    assert_ne!(cam.on_air(), new);
    assert_eq!(qr_passphrase(&ts), cam.on_air());
    let prefs = std::fs::read_to_string(ts.state.v1.store.path("camweb.json")).unwrap_or_default();
    assert!(
        !prefs.contains("hotspot_passphrase"),
        "camweb keeps no copy"
    );
}

/// A phone that is just pairing, and a browser code on the screen, do not outlive *Forget all*.
#[test]
fn forget_all_closes_an_open_pairing_and_sign_in() {
    if !need_ffmpeg() {
        return;
    }
    let cam = camera_netd();
    let ts = server(&cam.socket);
    let v1 = &ts.state.v1;
    let o = camweb::ctl::command(v1, "pair-open");
    camweb::ctl::command(v1, "login-open");
    let c = ts.client();
    let r = c
        .pair_qr(o["qr"].as_str().expect("qr"), "phone", "phone")
        .expect("asks");
    assert_eq!(forget_all(&ts)["rotated"], true);
    assert_eq!(camweb::ctl::command(v1, "pair-approve")["ok"], false);
    assert!(c.confirm_pairing(&r).is_err());
    let st = camweb::ctl::command(v1, "status");
    assert_eq!(
        (&st["pairing"]["state"], &st["web_login"]["state"]),
        (&json!("closed"), &json!("closed"))
    );
    assert!(v1.lock().clients.is_empty());
}

#[test]
fn factory_reset_on_the_home_network_changes_the_password_and_forgets_that_network() {
    if !need_ffmpeg() {
        return;
    }
    let cam = camera_netd();
    cam.netd
        .home_set("Home Net", "correct horse battery", true)
        .expect("home");
    cam.netd.set_mode(Mode::Home).expect("home mode");
    let ts = server(&cam.socket);
    let (a, b) = (ts.pair("a"), ts.pair("b"));
    let mut own = a.client.open_events(None).expect("events");
    let mut other = b.client.open_events(None).expect("events");
    let old = cam.netd.hotspot()["passphrase"].clone();
    let id = get(ts.addr, "/api/v1/hello").json()["camera_id"].clone();

    let r = a.client.action(CameraAction::FactoryReset, true);
    assert_eq!(
        r.expect("the answer gets out"),
        ActionResult {
            rotated: Some(true),
            home_cleared: Some(true)
        }
    );
    assert_eq!((close_code(&mut own), close_code(&mut other)), (4002, 4002));
    assert!(is_revoked(a.client.status()) && is_revoked(b.client.status()));
    assert_ne!(get(ts.addr, "/api/v1/hello").json()["camera_id"], id);

    // Saved already (a power cut now is fine), applied later.
    let saved = cam.saved();
    assert_ne!(saved["passphrase"], old);
    assert_eq!(
        (&saved["home"], &saved["mode"]),
        (&json!(null), &json!("hotspot"))
    );
    let up = || cam.netd.status()["hotspot"]["state"].clone();
    cam.netd.tick();
    assert_eq!(
        up(),
        "down",
        "the home network stays until the answer is out"
    );
    cam.later(5);
    assert_eq!(up(), "up");
    assert_eq!(cam.on_air(), saved["passphrase"]);

    // Twice in a row, by the phone that paired in between.
    let c = ts.pair("c");
    assert_eq!(qr_passphrase(&ts), cam.on_air());
    let r = c.client.action(CameraAction::FactoryReset, true);
    assert_eq!(r.expect("reset").rotated, Some(true));
    cam.later(5);
    assert_ne!(cam.on_air(), saved["passphrase"]);
    assert_eq!(qr_passphrase(&ts), cam.on_air());
    ts.pair("d").client.status().expect("paired again");
}

/// An older camweb could leave a passphrase of its own in its prefs: hostapd's counts.
#[test]
fn a_passphrase_left_in_the_prefs_does_not_reach_the_qr_code() {
    if !need_ffmpeg() {
        return;
    }
    let cam = camera_netd();
    let ts = server(&cam.socket);
    ts.state.v1.lock().prefs.hotspot_passphrase = Some("zzzzz-zzzzz-zzzzz-zzzzz".into());
    assert_eq!(qr_passphrase(&ts), cam.on_air());
}

#[test]
fn a_netd_that_refuses_keeps_the_password_and_camweb_says_so() {
    if !need_ffmpeg() {
        return;
    }
    let cam = camera_netd();
    let ts = server(&cam.socket);
    let old = cam.on_air();
    // /data is full: netd cannot save, so it changes nothing.
    cam.sys.deny_writes(STATE);
    let p = ts.pair("phone");
    assert_eq!(
        forget_all(&ts),
        json!({"ok": true, "revoked": 1, "rotated": false})
    );
    assert!(
        is_revoked(p.client.status()),
        "the key is gone all the same"
    );
    let p = ts.pair("phone");
    assert!(matches!(
        p.client.rotate_hotspot_passphrase(),
        Err(ClientError::Api { status: 503, .. })
    ));
    let r = p.client.action(CameraAction::FactoryReset, true);
    assert_eq!(
        r.expect("answers"),
        ActionResult {
            rotated: Some(false),
            home_cleared: Some(false)
        }
    );
    assert!(is_revoked(p.client.status()));
    cam.later(10);
    assert_eq!(cam.on_air(), old);
    assert_eq!(qr_passphrase(&ts), old, "still the way back in");
}

/// A stand-in for netd: `hotspot` answers with the passphrase of the moment, `subscribe` is
/// kept, and `rotate` does what `rotate` says.
fn stub(socket: &Path, rotate: impl Fn(&mut String, UnixStream) + Send + 'static) {
    let l = UnixListener::bind(socket).expect("bind");
    std::thread::spawn(move || {
        let mut pass = String::from("abcde-fghjk-mnpqr-stuvw");
        let mut kept = Vec::new();
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            let mut line = String::new();
            let _ = BufReader::new(c.try_clone().expect("clone")).read_line(&mut line);
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            match req["cmd"].as_str() {
                Some("hotspot") => {
                    let r = json!({"v": 1, "ok": true, "hotspot": {"ssid": "DTT-A800S-532C",
                        "bssid": "00:00:5e:00:53:2c", "passphrase": pass, "security": "wpa2-psk"}});
                    let _ = c.write_all(format!("{r}\n").as_bytes());
                }
                Some("subscribe") => {
                    let _ = c.write_all(b"{\"v\":1,\"ok\":true}\n");
                    kept.push(c);
                }
                Some("rotate") => rotate(&mut pass, c),
                _ => {}
            }
        }
    });
}

#[test]
fn a_netd_that_is_down_or_silent_keeps_nobody_paired_and_nobody_waiting() {
    if !need_ffmpeg() {
        return;
    }
    let dir = TempDir::new();
    let sock = dir.path().join("netd.sock");
    let kept = std::sync::Mutex::new(Vec::new());
    stub(&sock, move |pass, c| {
        let mut kept = kept.lock().unwrap();
        if kept.is_empty() {
            // Takes the request and never answers.
            kept.push(c);
        } else {
            // Dies with the answer, but the new passphrase is saved.
            *pass = "zyxwv-tsrqp-nmkjh-gfedc".into();
        }
    });
    let ts = server(&sock);
    let rotated = || {
        let p = ts.pair("phone");
        let t = Instant::now();
        let r = forget_all(&ts);
        assert!(is_revoked(p.client.status()));
        // The screen waits 12 s (shell/src/device.rs).
        assert!(t.elapsed() < Duration::from_secs(9), "{:?}", t.elapsed());
        assert_eq!(r["revoked"], 1);
        r["rotated"].clone()
    };
    assert_eq!(rotated(), false, "silent, and it has the old passphrase");
    assert_eq!(qr_passphrase(&ts), "abcde-fghjk-mnpqr-stuvw");
    assert_eq!(rotated(), true, "only the answer was lost");
    assert_eq!(qr_passphrase(&ts), "zyxwv-tsrqp-nmkjh-gfedc");
    // Gone; what it said before still makes a QR code.
    std::fs::remove_file(&sock).expect("remove");
    assert_eq!(rotated(), false);
    assert_eq!(qr_passphrase(&ts), "zyxwv-tsrqp-nmkjh-gfedc");
}
