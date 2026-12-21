//! The bridge over its sockets, against a fake camera tree (the files and values seen on the
//! camera, 19 Dec 2026), a fake nvconf and a fake netd.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

fn w(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn fake_camera() -> PathBuf {
    let root = std::env::temp_dir().join(format!("stockbridge-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let ip = "sys/class/power_supply/battery/subsystem/battery/device/ip6303";
    w(&root, "tmp/rec_status", "1");
    w(&root, "tmp/cardv_fifo", "");
    w(
        &root,
        "tmp/cgi_config.bin",
        "\x01\x00RearCamStatus=DISCONNECT;;\nCamera.Menu.ApkGetMic=OFF;;\nCamera.Menu.VideoRes=3840x2160P30;;\nCamera.Menu.Timelapse=OFF;;\n",
    );
    w(
        &root,
        "proc/mounts",
        "/dev/mmcblk0p1 /mnt/mmc vfat rw,noatime 0 0\n",
    );
    let t = now();
    w(
        &root,
        "mnt/mmc/GPSData000008.txt",
        &format!("$V02\n{t},A,12.972100,77.595100,26482,1389,1.00,2.08,1.98,NO.mp4,0,0,0\n"),
    );
    w(&root, "mnt/mmc/Photo/Front/.keep", "");
    w(
        &root,
        "mnt/mmc/Event/Front/EV20261219-011453-082134F.mp4",
        "",
    );
    for (a, v) in [
        ("NTC", "46"),
        ("VBAT", "4070"),
        ("DC", "1"),
        ("ACC", "0"),
        ("CHG", "0"),
        ("SDINSERT", "1"),
        ("SWWDOG", ""),
    ] {
        w(&root, &format!("{ip}/{a}"), &format!("{v}\n"));
    }
    w(&root, "sys/class/power_supply/battery/capacity", "81\n");
    w(&root, "sys/class/mstar/msys/TEMP_R", "Temperature 81\n");
    // nvconf: `set 0 KEY VAL` rewrites the store like the real one.
    let store = root.join("tmp/cgi_config.bin");
    w(
        &root,
        "bin/nvconf",
        &format!(
            "#!/bin/sh\n[ \"$1\" = set ] || exit 1\nsed -i.bak \"s/^$3=[^;]*;;/$3=$4;;/\" '{}'\n",
            store.display()
        ),
    );
    std::process::Command::new("chmod")
        .args(["+x", root.join("bin/nvconf").to_str().unwrap()])
        .status()
        .unwrap();
    root
}

fn fake_netd(path: PathBuf) {
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let reply = match req["cmd"].as_str() {
                Some("status") => json!({"v":1,"ok":true,"mode":"home",
                    "hotspot":{"ssid":"DTT-A800S-7F2C","state":"down"},
                    "home":{"configured":true,"connected":true,"ssid":"home-wifi","ip":"192.168.1.50"}}),
                Some("hotspot") => json!({"v":1,"ok":true,
                    "hotspot":{"ssid":"DTT-A800S-7F2C","passphrase":"k7m2p-xq4rt-9hnwe-c3vja","state":"down"}}),
                _ => json!({"v":1,"ok":false}),
            };
            let _ = (&s).write_all(format!("{reply}\n").as_bytes());
        }
    });
}

struct Conn {
    r: BufReader<UnixStream>,
}

impl Conn {
    fn open(p: &Path) -> Conn {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(s) = UnixStream::connect(p) {
                s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
                return Conn {
                    r: BufReader::new(s),
                };
            }
            assert!(Instant::now() < deadline, "no socket {}", p.display());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn cmd(&mut self, c: &str) -> Value {
        self.r
            .get_mut()
            .write_all(format!("{c}\n").as_bytes())
            .unwrap();
        self.line()
    }
    fn line(&mut self) -> Value {
        let mut l = String::new();
        self.r.read_line(&mut l).unwrap();
        serde_json::from_str(&l).unwrap_or_else(|_| panic!("not JSON: {l:?}"))
    }
}

#[test]
fn feeds_and_commands() {
    let root = fake_camera();
    let sock = |n: &str| root.join(format!("{n}.sock"));
    fake_netd(sock("netd-real"));
    let cfg = stockbridge::Config {
        root: root.clone(),
        recorderd: sock("recorderd"),
        netd_feed: sock("netd"),
        netd: sock("netd-real"),
        nvconf: root.join("bin/nvconf"),
        iw: root.join("bin/no-iw"),
        ..Default::default()
    };
    std::thread::spawn(move || stockbridge::run(cfg));

    // recorderd feed: the snapshot carries the four sections.
    let mut rec = Conn::open(&sock("recorderd"));
    let snap = rec.cmd("subscribe");
    assert_eq!(snap["type"], "snapshot");
    let d = &snap["data"];
    assert_eq!(d["recording"]["state"], "recording");
    assert_eq!(d["recording"]["audio"], false);
    assert!(d["recording"]["since"].as_str().unwrap().ends_with('Z'));
    assert_eq!(d["cameras"]["front"]["resolution"], "2160p");
    assert_eq!(d["cameras"]["rear"]["state"], "absent");
    assert_eq!(d["sd"]["state"], "ok");
    assert!(d["sd"]["total_bytes"].as_u64().unwrap() > 0);
    assert_eq!(d["gps"]["fix"], "2d");
    assert!((d["gps"]["speed_mps"].as_f64().unwrap() - 13.89).abs() < 1e-9);

    // cardv writes rear clips while the store still says DISCONNECT (the car test, 20 Dec):
    // the rear dot follows the clips.
    for (dir, name) in [
        ("Normal/Front", "NO20261220-195700-000123F.mp4"),
        ("Normal/Back", "NO20261220-195700-000123B.mp4"),
    ] {
        let d = root.join("mnt/mmc").join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(name), b"").unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let m = rec.line();
        if m["type"] == "state" && m["data"]["cameras"]["rear"]["state"] == "ok" {
            break;
        }
        assert!(Instant::now() < deadline, "rear never ok: {m}");
    }

    // Commands on a second connection; the FIFO gets cardv's commands.
    let mut c = Conn::open(&sock("recorderd"));
    assert_eq!(c.cmd("photo")["ok"], true);
    assert_eq!(c.cmd("mic on")["ok"], true);
    // The view switch: only changes reach cardv; `off` and `sleep` need nothing.
    assert_eq!(c.cmd("video front")["ok"], true);
    assert_eq!(c.cmd("video rear")["ok"], true);
    assert_eq!(c.cmd("video off")["ok"], true);
    assert_eq!(c.cmd("video sleep")["ok"], true);
    assert_eq!(c.cmd("video rear")["ok"], true);
    assert_eq!(c.cmd("video front+rear-high")["ok"], true);
    assert_eq!(c.cmd("video sideways")["error"], "invalid_value");
    assert_eq!(c.cmd("bogus")["error"], "unknown_command");
    assert_eq!(c.cmd("mark")["ok"], true);
    let fifo = std::fs::read_to_string(root.join("tmp/cardv_fifo")).unwrap();
    assert_eq!(
        fifo,
        "capture\naudiorec 0\ndisp switch 1\ndisp switch 2\nlock 1\n"
    );
    // cardv moves the clip to Event: a moment_marked event follows; the mic change shows up.
    w(
        &root,
        "mnt/mmc/Event/Front/EV20261219-011553-082135F.mp4",
        "",
    );
    let mut saw_mic = false;
    let mut saw_mark = false;
    let deadline = Instant::now() + Duration::from_secs(12);
    while !(saw_mic && saw_mark) && Instant::now() < deadline {
        let m = rec.line();
        if m["type"] == "state" && m["data"]["recording"]["audio"] == true {
            saw_mic = true;
        }
        if m["type"] == "event" && m["data"]["kind"] == "moment_marked" {
            assert_eq!(
                m["data"]["clip_ids"],
                json!(["Event/EV20261219-011553-082135"])
            );
            saw_mark = true;
        }
    }
    assert!(saw_mic && saw_mark, "mic {saw_mic} mark {saw_mark}");

    // netd feed.
    let mut n = Conn::open(&sock("netd"));
    let s = n.cmd("subscribe");
    assert_eq!(s["data"]["wifi"]["mode"], "home");
    assert_eq!(s["data"]["wifi"]["hotspot"]["ssid"], "DTT-A800S-7F2C");
    assert_eq!(s["data"]["wifi"]["home"]["ip"], "192.168.1.50");
    let wd = Conn::open(&sock("netd")).cmd("wifi-details");
    assert_eq!(wd["passphrase"], "k7m2p-xq4rt-9hnwe-c3vja");

    // A lock: cardv writes `2` (and a new mtime); still recording, `since` unchanged.
    let since = d["recording"]["since"].clone();
    std::thread::sleep(Duration::from_millis(1100));
    w(&root, "tmp/rec_status", "2\0");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let m = rec.line();
        if m["type"] == "state" && m["data"]["recording"]["event_active"] == true {
            assert_eq!(m["data"]["recording"]["state"], "recording");
            assert_eq!(m["data"]["recording"]["since"], since);
            break;
        }
        assert!(Instant::now() < deadline);
    }

    // Recording stops: the feed says so and `since` goes.
    w(&root, "tmp/rec_status", "0");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let m = rec.line();
        if m["type"] == "state" && m["data"]["recording"]["state"] == "stopped" {
            assert!(m["data"]["recording"].get("since").is_none());
            assert!(m["data"]["recording"]["state"] == "stopped");
            break;
        }
        assert!(Instant::now() < deadline);
    }
    let _ = std::fs::remove_dir_all(&root);
}
