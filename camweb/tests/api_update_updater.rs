//! API.md §11 against `dtt-updater serve`'s socket protocol (updater/README.md "Socket (for
//! camweb)"), with stand-ins for the updater and for dtt-supervisor, which starts the updater
//! on demand (`start:updater`). Upload is staged in RAM, on `/data` or on the card, the first of
//! them that can be written; verify and install go to the updater.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camweb::device::Device as _;
use common::{Opts, TestServer, test_server_opts};
use dtt_core::encoding::sha256_hex;
use serde_json::{Value, json};

/// What the stand-in updater saw and how it answers.
#[derive(Default)]
struct Fake {
    armed: AtomicBool,
    /// Every request line, in order.
    requests: Mutex<Vec<Value>>,
    /// Supervisor starts.
    starts: AtomicUsize,
    running: AtomicBool,
    /// The add-on's program: a package starting with `addon:` puts it there.
    navd: std::sync::OnceLock<PathBuf>,
}

/// The updater: `status`, `verify` (a package starting with `refuse:<code>` fails with that
/// code, others are version 0.0.2), `install` (progress lines, then `restarting` and the
/// connection ends, as before a reboot). The staging rule is the updater's: the file must be
/// inside one of `staging`.
fn spawn_updater(sock: PathBuf, staging: Vec<PathBuf>, fake: Arc<Fake>) {
    let _ = std::fs::remove_file(&sock);
    let l = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut line = String::new();
            if BufReader::new(c.try_clone().unwrap())
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            fake.requests.lock().unwrap().push(req.clone());
            let staged = |p: &Value| -> Result<Vec<u8>, String> {
                let p = Path::new(p.as_str().ok_or("path missing")?);
                let real = std::fs::canonicalize(p).map_err(|e| e.to_string())?;
                if !staging
                    .iter()
                    .any(|d| std::fs::canonicalize(d).is_ok_and(|d| real.starts_with(d)))
                {
                    return Err("package is not in a staging directory".into());
                }
                std::fs::read(&real).map_err(|e| e.to_string())
            };
            let reply = match req["op"].as_str() {
                Some("status") => json!({"ok": true,
                    "current": {"version": "0.0.1", "counter": 1}, "floor": 1,
                    "armed": fake.armed.load(Ordering::SeqCst), "running_slot": "a",
                    "confirmed_slot": "a", "trial": null, "pending": null, "code": null}),
                Some("verify") => match staged(&req["path"]) {
                    Ok(b) if b.starts_with(b"refuse:") => {
                        let code = String::from_utf8_lossy(&b[7..])
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .to_owned();
                        json!({"ok": false, "code": code, "error": "refused by the test"})
                    }
                    Ok(_) => json!({"ok": true, "state": "verified", "version": "0.0.2"}),
                    Err(e) => json!({"ok": false, "code": "refused", "error": e}),
                },
                Some("remove_addon") => {
                    assert_eq!(req["name"], "navd");
                    let _ = std::fs::remove_file(fake.navd.get().unwrap());
                    json!({"ok": true})
                }
                Some("install") => match staged(&req["path"]) {
                    Ok(b) if b.starts_with(b"addon:") => {
                        std::fs::write(fake.navd.get().unwrap(), b"navd").unwrap();
                        json!({"ok": true, "state": "idle", "restarted": ["navd"]})
                    }
                    Ok(_) => {
                        for (s, p) in [("verifying", 0), ("installing", 50), ("installing", 100)] {
                            let ev = json!({"event": "progress", "state": s, "progress_pct": p});
                            let _ = writeln!(c, "{ev}");
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        let _ = writeln!(
                            c,
                            "{}",
                            json!({"ok": true, "state": "restarting", "trial_slot": "b"})
                        );
                        continue; // the reboot: no more lines
                    }
                    Err(e) => json!({"ok": false, "code": "refused", "error": e}),
                },
                _ => json!({"ok": false, "code": "bad_manifest", "error": "unknown op"}),
            };
            let _ = writeln!(c, "{reply}");
        }
    });
}

/// The supervisor: `start updater` starts the stand-in unless it runs.
fn spawn_supervisor(sock: PathBuf, updater: PathBuf, staging: Vec<PathBuf>, fake: Arc<Fake>) {
    let l = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut line = String::new();
            if BufReader::new(c.try_clone().unwrap())
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                (v["op"].as_str(), v["name"].as_str()),
                (Some("start"), Some("updater"))
            );
            fake.starts.fetch_add(1, Ordering::SeqCst);
            if !fake.running.swap(true, Ordering::SeqCst) {
                // Like the real one, the socket appears a moment after the start.
                let (u, s, f) = (updater.clone(), staging.clone(), fake.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    spawn_updater(u, s, f);
                });
            }
            let _ = c.write_all(b"{\"ok\":true}\n");
        }
    });
}

struct Setup {
    ts: TestServer,
    fake: Arc<Fake>,
    data: PathBuf,
    ram: PathBuf,
}

fn setup() -> Setup {
    let dir = std::env::temp_dir().join(format!(
        "camweb-updater-{}-{}",
        std::process::id(),
        next_suffix()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fake = Arc::new(Fake::default());
    fake.armed.store(true, Ordering::SeqCst);
    let data = dir.join("data-update");
    std::fs::create_dir_all(&data).unwrap();
    // Not there yet, as on an image without the RAM disk.
    let ram = dir.join("ram-update");
    let navd = dir.join("navd");
    fake.navd.set(navd.clone()).unwrap();
    let ts = test_server_opts(Opts {
        navd_file: Some(navd),
        updater: Some(camweb::v1::updater::UpdaterCfg {
            socket: dir.join("updater.sock"),
            supervisor: Some(dir.join("supervisor.sock")),
            ram_staging: Some(ram.clone()),
            data_staging: Some(data.clone()),
        }),
        ..Opts::default()
    });
    let staging = vec![
        ts.mock.sd_root().join(".dtt-update"),
        data.clone(),
        ram.clone(),
    ];
    spawn_supervisor(
        dir.join("supervisor.sock"),
        dir.join("updater.sock"),
        staging,
        fake.clone(),
    );
    Setup {
        ts,
        fake,
        data,
        ram,
    }
}

/// A number of its own for each test's directory (two tests can read the same clock).
fn next_suffix() -> usize {
    static N: AtomicUsize = AtomicUsize::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

fn err(r: &common::Resp) -> (u16, String) {
    (
        r.status,
        r.json()["error"]["code"].as_str().unwrap_or("").to_owned(),
    )
}

fn put(
    ts: &TestServer,
    p: &common::Phone,
    sha: &str,
    pkg: &[u8],
    off: usize,
    end: usize,
) -> common::Resp {
    let s = ts.signer(&p.kid, p.key);
    let q = if off == 0 {
        format!("?offset=0&size={}", pkg.len())
    } else {
        format!("?offset={off}")
    };
    ts.signed(
        &s,
        "PUT",
        &format!("/api/v1/update/package/{sha}{q}"),
        Some(&pkg[off..end]),
        &[("Content-Type", "application/octet-stream")],
    )
}

fn wait_state(c: &dtt_core::client::ApiClient, want: &str) -> Value {
    let t0 = Instant::now();
    loop {
        let u = c.call_json("GET", &["update"], &[], None).expect("update");
        if u["state"] == want {
            return u;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "update stuck at {u}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Upload, verify and install of a slot package through the updater, started on demand.
#[test]
fn upload_verify_and_install_go_to_the_updater() {
    let Setup { ts, fake, data, .. } = setup();
    let p = ts.pair("phone");
    let c = &p.client;
    // Nothing started the updater yet; GET /update does, and reports what it says.
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
    let u = c.call_json("GET", &["update"], &[], None).expect("update");
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    assert_eq!(u["armed"], json!(true), "{u}");
    assert_eq!(u["current"], json!({"version": "0.0.1", "counter": 1}));
    assert_eq!(u["state"], "idle");

    // Not armed (the updater's word, asked again before the first chunk): nothing staged.
    fake.armed.store(false, Ordering::SeqCst);
    let pkg: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let sha = sha256_hex(&pkg);
    let r = put(&ts, &p, &sha, &pkg, 0, 100_000);
    assert_eq!(err(&r), (409, "not_armed".into()), "{}", r.text());
    let staged = data.join(format!("{sha}.pkg"));
    assert!(!staged.exists());
    assert_eq!(c.update_status().expect("status").armed, Some(false));
    fake.armed.store(true, Ordering::SeqCst);

    // Chunks are streamed to the staging directory.
    assert_eq!(put(&ts, &p, &sha, &pkg, 0, 100_000).status, 200);
    assert_eq!(std::fs::metadata(&staged).unwrap().len(), 100_000);
    assert_eq!(put(&ts, &p, &sha, &pkg, 100_000, 200_000).status, 200);
    assert_eq!(put(&ts, &p, &sha, &pkg, 200_000, 300_000).status, 200);
    let u = wait_state(c, "verified");
    assert_eq!(u["staged"], json!({"version": "0.0.2", "sha256": sha}));
    assert_eq!(std::fs::read(&staged).unwrap(), pkg);
    let verify = fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .find(|r| r["op"] == "verify")
        .cloned()
        .expect("verify asked");
    assert_eq!(verify["path"], json!(staged));

    // Install: the updater's progress, then `restarting` (a slot package; the camera reboots).
    c.call_json(
        "POST",
        &["update", "install"],
        &[],
        Some(&json!({"sha256": sha})),
    )
    .expect("install");
    let u = wait_state(c, "restarting");
    assert_eq!(u["staged"]["version"], "0.0.2");
    let install = fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .find(|r| r["op"] == "install")
        .cloned()
        .expect("install asked");
    assert_eq!(install["path"], json!(staged));
    let hist = c
        .call_json(
            "GET",
            &["events", "history"],
            &[("limit", "200".into())],
            None,
        )
        .expect("history");
    let states: Vec<&str> = hist["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|i| i["kind"] == "update")
        .filter_map(|i| i["state"].as_str())
        .collect();
    assert_eq!(
        states,
        ["verifying", "verified", "installing", "restarting"]
    );
    // While it restarts, no new upload.
    let r = put(&ts, &p, &sha, &pkg, 0, 100_000);
    assert_eq!(err(&r), (409, "busy".into()));
}

/// The updater refuses a package: `failed` with its code, the staged file removed. No card is
/// needed for an update.
#[test]
fn refused_packages_fail_with_the_updater_s_code_and_no_card_is_needed() {
    let Setup { ts, fake, data, .. } = setup();
    let p = ts.pair("phone");
    let c = &p.client;
    let mut pkg = b"refuse:rollback\n".to_vec();
    pkg.resize(50_000, 7);
    let sha = sha256_hex(&pkg);
    assert_eq!(put(&ts, &p, &sha, &pkg, 0, pkg.len()).status, 200);
    let u = wait_state(c, "failed");
    assert_eq!(u["code"], "rollback", "{u}");
    let staged = data.join(format!("{sha}.pkg"));
    assert!(!staged.exists(), "a refused package is removed");
    assert!(c.update_upload_progress(&sha).expect("progress").is_none());

    // No card: staged in /data, and the updater reads it from there.
    ts.mock.set_sd_mounted(false);
    let pkg: Vec<u8> = (0..70_000u32).map(|i| (i % 241) as u8).collect();
    let sha = sha256_hex(&pkg);
    assert_eq!(put(&ts, &p, &sha, &pkg, 0, pkg.len()).status, 200);
    let u = wait_state(c, "verified");
    assert_eq!(u["staged"]["version"], "0.0.2");
    let in_data = data.join(format!("{sha}.pkg"));
    assert_eq!(std::fs::read(&in_data).unwrap(), pkg);
    // Cancel removes it.
    c.call_json("DELETE", &["update", "package", &sha], &[], None)
        .expect("cancel");
    assert!(!in_data.exists());
    ts.mock.set_sd_mounted(true);
    // One start served every request (the stand-in never exits).
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
}

/// Staging: the RAM disk first; a place where camweb cannot make the file is passed over for the
/// next one (on the camera only root can write the mounted card, and an update must not end
/// there).
#[test]
fn a_package_is_staged_where_camweb_can_write() {
    use std::os::unix::fs::PermissionsExt as _;
    let Setup { ts, data, ram, .. } = setup();
    let p = ts.pair("phone");
    let c = &p.client;
    let card = ts.mock.sd_root().join(".dtt-update");
    let upload = |fill: u8| {
        let pkg = vec![fill; 40_000];
        let sha = sha256_hex(&pkg);
        let r = put(&ts, &p, &sha, &pkg, 0, pkg.len());
        assert_eq!(r.status, 200, "{}", r.text());
        wait_state(c, "verified");
        format!("{sha}.pkg")
    };
    // The RAM disk is there, and the others too.
    std::fs::create_dir_all(&ram).unwrap();
    let name = upload(1);
    assert!(ram.join(&name).exists());
    assert!(!data.join(&name).exists() && !card.join(&name).exists());
    // RAM cannot be made (a file is in the way), /data/update is there but belongs to someone
    // else: the card.
    std::fs::remove_dir_all(&ram).unwrap();
    std::fs::write(&ram, b"").unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(data.join("probe"), b"").is_ok() {
        eprintln!("running as root: the directory is made unusable another way");
        std::fs::remove_dir_all(&data).unwrap();
        std::fs::write(&data, b"").unwrap();
    }
    let name = upload(2);
    assert!(card.join(&name).exists());
    // And with the card not writable either, the upload says so instead of starting.
    std::fs::remove_dir_all(&card).unwrap();
    std::fs::write(&card, b"").unwrap();
    let pkg = vec![3u8; 1000];
    let r = put(&ts, &p, &sha256_hex(&pkg), &pkg, 0, pkg.len());
    assert_eq!(r.status, 500, "{}", r.text());
    assert!(r.text().contains("staging"), "{}", r.text());
    std::fs::remove_file(&card).unwrap();
}

/// An updater that cannot be started: GET /update still answers (without `armed`), an
/// upload gets 503 `updater_unavailable` and stages nothing.
#[test]
fn no_updater_means_503_and_no_armed_field() {
    let dir = std::env::temp_dir().join(format!("camweb-noupdater-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ts = test_server_opts(Opts {
        updater: Some(camweb::v1::updater::UpdaterCfg {
            socket: dir.join("updater.sock"),
            supervisor: None,
            ram_staging: None,
            data_staging: None,
        }),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let u = p
        .client
        .call_json("GET", &["update"], &[], None)
        .expect("update");
    assert!(u.get("armed").is_none(), "{u}");
    let pkg = vec![1u8; 1000];
    let sha = sha256_hex(&pkg);
    let r = put(&ts, &p, &sha, &pkg, 0, pkg.len());
    assert_eq!(err(&r), (503, "updater_unavailable".into()), "{}", r.text());
    assert!(
        !ts.mock
            .sd_root()
            .join(".dtt-update")
            .join(format!("{sha}.pkg"))
            .exists()
    );
}

/// navd is not in the firmware: without it no map, route or guidance; the phone installs it on
/// a camera that has no A/B boot script, and removes it again.
#[test]
fn the_navigation_add_on_comes_and_goes() {
    let Setup { ts, fake, data, .. } = setup();
    fake.armed.store(false, Ordering::SeqCst);
    let p = ts.pair("phone");
    let c = &p.client;
    let refused = |e: dtt_core::client::ClientError| match e {
        dtt_core::client::ClientError::Api { status, code, .. } => (status, code),
        e => panic!("{e}"),
    };
    let missing = (409, "addon_missing".to_owned());
    let mut on = serde_json::Map::new();
    on.insert("route_guidance".into(), "ON".into());

    assert!(!c.nav_status().expect("status").addon);
    let e = c.nav_upload_chunk(&"0".repeat(32), 0, Some(4096), &[0; 4096]);
    assert_eq!(refused(e.expect_err("map")), missing);
    let e = c.nav_set_route(b"DTTRTE01").expect_err("route");
    assert_eq!(refused(e), missing);
    // The switch is the owner's wish: it is kept, and stays off here.
    c.patch_settings(&on).expect("guidance");
    assert!(c.nav_status().expect("status").guidance_on);
    on.insert("route_guidance".into(), "OFF".into());
    c.patch_settings(&on).expect("off");
    on.insert("route_guidance".into(), "ON".into());

    // An update is still refused; the add-on is taken.
    let file = ts.dir.path().join("navigation.dttpkg");
    std::fs::write(&file, [b"addon:".as_slice(), &[7; 60_000]].concat()).unwrap();
    let e = c
        .upload_update_file(&file, &mut |_| true)
        .expect_err("not armed");
    assert_eq!(refused(e), (409, "not_armed".into()));
    let sent = c.upload_addon_file(&file, &mut |_| true).expect("sent");
    wait_state(c, "verified");
    c.install_update(&sent.sha256).expect("install");
    wait_state(c, "idle");
    assert!(!data.join(format!("{}.pkg", sent.sha256)).exists());
    let st = c.nav_status().expect("status");
    assert!(st.addon && !st.guidance_on);
    c.patch_settings(&on).expect("guidance");
    assert!(c.nav_status().expect("status").guidance_on);

    // Removed: guidance goes off with it. Twice is no error.
    for _ in 0..2 {
        let st = c.nav_remove_addon().expect("removed");
        assert!(!st.addon && !st.guidance_on);
    }
}
