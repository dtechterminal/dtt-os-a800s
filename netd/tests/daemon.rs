//! The daemon against a fake camera, and the socket contract over a real Unix socket.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::{HW_MAC, camera, cmds, netfilter};
use netd::daemon::{Config, Netd};
use netd::fake::FakeSys;
use netd::passphrase;
use netd::sys::CmdOutput;
use serde_json::{Value, json};

const CONF: &str = "/run/netd/hostapd.conf";

fn netd(sys: &Arc<FakeSys>, cfg: Config) -> Arc<Netd> {
    Arc::new(Netd::new(sys.clone(), cfg).expect("netd"))
}

fn conf_value(sys: &FakeSys, key: &str) -> Option<String> {
    let text = sys.get_string(CONF)?;
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")).map(String::from))
}

/// hostapd exits at once when `fails(conf)` is true.
fn hostapd_fails_when(sys: &Arc<FakeSys>, fails: impl Fn(&str) -> bool + Send + Sync + 'static) {
    let s = Arc::downgrade(sys);
    sys.on("/usr/sbin/hostapd /run/netd/hostapd.conf", move |_| {
        let conf = s
            .upgrade()
            .and_then(|s| s.get_string(CONF))
            .unwrap_or_default();
        if fails(&conf) {
            CmdOutput::failure(1, "nl80211: Could not configure driver mode")
        } else {
            CmdOutput::success("")
        }
    });
}

fn running(sys: &FakeSys, prefix: &str) -> usize {
    sys.running()
        .iter()
        .filter(|(_, l)| l.starts_with(prefix))
        .count()
}

#[test]
fn first_start_wpa2_on_5ghz_with_the_hardware_bssid() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    let st = n.status();
    let h = &st["hotspot"];
    assert_eq!(h["state"], "up");
    assert_eq!(h["band"], "5ghz");
    assert_eq!(h["channel"], 36);
    // hostapd 2.7 of firmware 2.2.31ww has no SAE and no PMF: WPA2-PSK, CCMP only.
    assert_eq!(h["security"], "wpa2-psk");
    assert_eq!(h["bssid"], HW_MAC);
    assert_eq!(h["ssid"], "DTT-A800S-532C");
    assert_eq!(h["generation"], 1);
    assert!(
        h.get("passphrase").is_none(),
        "status never carries the passphrase"
    );
    assert_eq!(st["capabilities"]["wpa3"], false);

    let full = n.hotspot();
    let p = full["passphrase"].as_str().unwrap();
    assert!(passphrase::is_valid(p));
    assert_eq!(conf_value(&sys, "wpa_passphrase").as_deref(), Some(p));
    assert_eq!(conf_value(&sys, "wpa").as_deref(), Some("2"));
    assert_eq!(conf_value(&sys, "rsn_pairwise").as_deref(), Some("CCMP"));
    assert_eq!(conf_value(&sys, "bssid").as_deref(), Some(HW_MAC));
    assert_eq!(conf_value(&sys, "ieee80211w"), None);
    assert_eq!(sys.mode(CONF), Some(0o600));
    assert_eq!(sys.mode("/data/netd/state.json"), Some(0o600));

    // DHCP: no router, no DNS.
    let dhcp = sys.get_string("/run/netd/udhcpd.conf").unwrap();
    assert!(
        !dhcp
            .lines()
            .any(|l| l.starts_with("opt router") || l.starts_with("opt dns"))
    );

    let order: Vec<String> = sys.log();
    let pos = |needle: &str| order.iter().position(|l| l.contains(needle)).unwrap();
    assert!(pos(&format!("address {HW_MAC}")) < pos("spawn: /usr/sbin/hostapd"));
    assert!(pos("addr add 192.168.1.1/24 dev wlan0") < pos("spawn: /usr/sbin/hostapd"));
    assert!(pos("spawn: /usr/sbin/hostapd") < pos("spawn: /usr/sbin/udhcpd -f"));

    // No netfilter in this kernel: nothing tried, reported as unavailable.
    assert_eq!(st["firewall"]["state"], "unavailable");
    assert!(cmds(&sys, "run: /usr/sbin/iptables").is_empty());

    // The passphrase never reaches netd's own log.
    for l in n.take_log() {
        assert!(!l.contains(p), "{l}");
    }

    // Restart: same identity and passphrase.
    n.shutdown();
    assert_eq!(running(&sys, "/usr/sbin/hostapd"), 0);
    assert_eq!(running(&sys, "/usr/sbin/udhcpd"), 0);
    let again = netd(&sys, Config::default());
    assert_eq!(again.hotspot()["passphrase"], p);
    assert_eq!(again.hotspot()["bssid"], HW_MAC);
}

#[test]
fn falls_back_to_24ghz_with_the_same_bssid() {
    let sys = camera(false);
    hostapd_fails_when(&sys, |conf| conf.contains("hw_mode=a"));
    let n = netd(&sys, Config::default());
    n.start();
    let h = n.status()["hotspot"].clone();
    assert_eq!(
        (
            h["state"].as_str(),
            h["band"].as_str(),
            h["channel"].as_u64()
        ),
        (Some("up"), Some("2.4ghz"), Some(6))
    );
    let tried: Vec<String> = cmds(&sys, "spawn: /usr/sbin/hostapd");
    assert_eq!(tried.len(), 5, "36, 40, 44, 48, then 2.4 GHz: {tried:?}");
    assert_eq!(conf_value(&sys, "bssid").as_deref(), Some(HW_MAC));
    assert_eq!(conf_value(&sys, "wpa").as_deref(), Some("2"));
    assert_eq!(running(&sys, "/usr/sbin/udhcpd"), 1);
}

#[test]
fn when_nothing_works_the_hotspot_stays_down_and_never_open() {
    let sys = camera(false);
    hostapd_fails_when(&sys, |_| true);
    let n = netd(&sys, Config::default());
    n.start();
    assert_eq!(n.status()["hotspot"]["state"], "down");
    assert_eq!(
        running(&sys, "/usr/sbin/udhcpd"),
        0,
        "no DHCP without hostapd"
    );
    assert!(cmds(&sys, "spawn: /usr/sbin/udhcpd").is_empty());
    // Every config tried was WPA2 with a passphrase.
    assert_eq!(conf_value(&sys, "wpa").as_deref(), Some("2"));
    assert!(passphrase::is_valid(
        &conf_value(&sys, "wpa_passphrase").unwrap()
    ));

    // Retried once a minute.
    sys.clear_log();
    sys.advance(30);
    n.tick();
    assert!(cmds(&sys, "spawn: /usr/sbin/hostapd").is_empty());
    sys.advance(30);
    hostapd_fails_when(&sys, |_| false);
    n.tick();
    assert_eq!(n.status()["hotspot"]["state"], "up");
    assert_eq!(n.status()["hotspot"]["channel"], 36);
}

#[test]
fn a_crashing_hostapd_is_restarted_then_the_next_channel_is_used() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    for _ in 0..2 {
        sys.crash("/usr/sbin/hostapd");
        n.tick();
        assert_eq!(n.status()["hotspot"]["channel"], 36);
        assert_eq!(running(&sys, "/usr/sbin/hostapd"), 1);
        assert_eq!(running(&sys, "/usr/sbin/udhcpd"), 1);
    }
    sys.crash("/usr/sbin/hostapd");
    n.tick();
    assert_eq!(n.status()["hotspot"]["state"], "up");
    assert_eq!(n.status()["hotspot"]["channel"], 40);
}

/// udhcpd dying leaves the hotspot up and phones without an address: it is started again at
/// once, then ever less often while it keeps dying, and logged once.
#[test]
fn a_dead_udhcpd_is_started_again() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    n.take_log();
    let tick = |secs: u64| {
        for _ in 0..secs {
            sys.advance(1);
            n.tick();
        }
    };
    tick(5);
    assert!(n.take_log().is_empty(), "nothing to do while it runs");
    sys.clear_log();
    sys.crash("/usr/sbin/udhcpd");
    tick(1);
    assert_eq!(running(&sys, "/usr/sbin/udhcpd"), 1);
    assert_eq!(running(&sys, "/usr/sbin/hostapd"), 1);
    assert!(
        cmds(&sys, "spawn: /usr/sbin/hostapd").is_empty(),
        "hostapd is left alone"
    );
    assert_eq!(n.status()["hotspot"]["state"], "up");
    tick(20);
    assert_eq!(
        n.take_log(),
        ["udhcpd: died; starting it again", "udhcpd: running again"]
    );
    // It exits at once every time: after 0, 5, 10, 20, 40, 60, 60 s.
    sys.on("/usr/sbin/udhcpd -f", |_| CmdOutput::failure(1, "no"));
    sys.clear_log();
    sys.crash("/usr/sbin/udhcpd");
    tick(200);
    assert_eq!(cmds(&sys, "spawn: /usr/sbin/udhcpd").len(), 7);
    assert_eq!(n.take_log(), ["udhcpd: died; starting it again"]);
    sys.on_ok("/usr/sbin/udhcpd -f", "");
    tick(125);
    assert_eq!(running(&sys, "/usr/sbin/udhcpd"), 1);
    assert_eq!(n.take_log(), ["udhcpd: running again"]);
}

#[test]
fn a_dead_udhcpc_is_started_again_while_the_supplicant_runs() {
    let sys = camera(true);
    sys.on_ok("/usr/sbin/iw dev wlan0 interface add", "");
    let n = netd(&sys, Config::default());
    n.start();
    sys.advance(1);
    n.tick();
    assert_eq!(running(&sys, "/sbin/udhcpc"), 0, "no home network");
    n.home_set("Home", "correct horse battery", true).unwrap();
    assert_eq!(running(&sys, "/sbin/udhcpc -f -i wlan1"), 1);
    sys.crash("/sbin/udhcpc");
    sys.advance(1);
    n.tick();
    assert_eq!(running(&sys, "/sbin/udhcpc -f -i wlan1"), 1);
    // Nothing for it to do without wpa_supplicant.
    sys.crash("/sbin/udhcpc");
    sys.crash("/usr/sbin/wpa_supplicant");
    sys.advance(10);
    n.tick();
    assert_eq!(running(&sys, "/sbin/udhcpc"), 0);
}

#[test]
fn rotation_is_saved_first_and_applied_later() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    let old = n.hotspot()["passphrase"].as_str().unwrap().to_string();
    let events = n.subscribe();
    sys.clear_log();

    let r = n.rotate(5, "forget_all").unwrap();
    let new = r["passphrase"].as_str().unwrap().to_string();
    assert_ne!(new, old);
    assert!(passphrase::is_valid(&new));
    assert_eq!(r["generation"], 2);
    assert_eq!(r["applies_in_s"], 5);
    // On disk before anything else; hostapd still runs the old one (the reply must reach the
    // phone over the old network).
    assert!(
        sys.get_string("/data/netd/state.json")
            .unwrap()
            .contains(&new)
    );
    assert_eq!(
        conf_value(&sys, "wpa_passphrase").as_deref(),
        Some(old.as_str())
    );
    assert!(cmds(&sys, "spawn:").is_empty());
    let ev: Value = serde_json::from_str(&events.try_recv().unwrap()).unwrap();
    assert_eq!(
        (ev["event"].as_str(), ev["reason"].as_str()),
        (Some("hotspot"), Some("rotated"))
    );
    assert_eq!(ev["hotspot"]["generation"], 2);

    sys.advance(4);
    n.tick();
    assert_eq!(
        conf_value(&sys, "wpa_passphrase").as_deref(),
        Some(old.as_str())
    );
    sys.advance(1);
    n.tick();
    assert_eq!(
        conf_value(&sys, "wpa_passphrase").as_deref(),
        Some(new.as_str())
    );
    assert_eq!(conf_value(&sys, "bssid").as_deref(), Some(HW_MAC));
    assert_eq!(running(&sys, "/usr/sbin/hostapd"), 1);
    let rest: Vec<String> = events.try_iter().collect();
    assert!(rest.iter().any(|e| e.contains("\"applied\"")), "{rest:?}");
    for e in &rest {
        assert!(
            !e.contains(&new) && !e.contains(&old),
            "an event carries a passphrase: {e}"
        );
    }
    assert!(n.hotspot().get("applies_in_s").is_none());
}

#[test]
fn rotation_that_cannot_be_saved_changes_nothing() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    let before = n.hotspot();
    sys.deny_writes("/data/netd/state.json");
    let e = n.rotate(0, "api").unwrap_err();
    assert_eq!(e.0, "unavailable");
    assert_eq!(n.hotspot()["passphrase"], before["passphrase"]);
    assert_eq!(n.hotspot()["generation"], 1);
}

/// A factory reset (`rotate`, then `home_clear`, both applied later) while netd is on a home
/// network with one interface: the client came over that network, so it stays up until the
/// answer is out; then the hotspot comes back, with the new passphrase, once. A power cut
/// before that starts the hotspot with the new passphrase and no home network.
#[test]
fn a_reset_on_the_home_network_answers_first_then_goes_back_to_the_hotspot() {
    let sys = camera(false);
    let cfg = || Config {
        home_iface: "wlan0".into(),
        ..Config::default()
    };
    let n = netd(&sys, cfg());
    n.start();
    n.home_set("Home Net", "correct horse battery", true)
        .unwrap();
    n.set_mode(netd::state::Mode::Home).unwrap();
    let old = n.hotspot()["passphrase"].as_str().unwrap().to_string();
    sys.clear_log();

    let new = n.rotate(5, "forget_all").unwrap()["passphrase"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(new, old);
    assert_eq!(n.home_clear(5).unwrap()["configured"], false);
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant"), 1, "still linked");
    n.tick();
    assert!(cmds(&sys, "spawn:").is_empty(), "nothing restarted yet");

    // The power goes now: the next start has the hotspot, the new passphrase and no home.
    let next = netd(&sys, cfg());
    assert_eq!(next.hotspot()["passphrase"], new.as_str());
    let st = next.status();
    assert_eq!(
        (st["mode"].as_str(), st["home"]["configured"].as_bool()),
        (Some("hotspot"), Some(false))
    );

    // It does not: the link drops and the hotspot starts, one time.
    sys.advance(5);
    n.tick();
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant"), 0);
    assert_eq!(cmds(&sys, "spawn: /usr/sbin/hostapd").len(), 1);
    assert_eq!(n.status()["hotspot"]["state"], "up");
    assert_eq!(
        conf_value(&sys, "wpa_passphrase").as_deref(),
        Some(new.as_str())
    );

    // Without the rotation (it was refused) the hotspot comes back all the same.
    n.home_set("Home Net", "correct horse battery", true)
        .unwrap();
    n.set_mode(netd::state::Mode::Home).unwrap();
    n.home_clear(5).unwrap();
    sys.advance(5);
    n.tick();
    assert_eq!(n.status()["hotspot"]["state"], "up");

    // A home network set meanwhile is not dropped.
    n.home_set("Home Net", "correct horse battery", true)
        .unwrap();
    n.set_mode(netd::state::Mode::Home).unwrap();
    n.home_clear(5).unwrap();
    n.home_set("Next Net", "correct horse battery", true)
        .unwrap();
    n.set_mode(netd::state::Mode::Home).unwrap();
    sys.advance(5);
    n.tick();
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant"), 1);
}

/// The two commands of a reset can fall in different seconds: the home link still goes before
/// the hotspot starts on the same interface, or the hotspot would lose its address. The same
/// for a hotspot tried again (`retry_at`) before the link is dropped.
#[test]
fn a_reset_over_two_seconds_keeps_the_hotspots_address() {
    let after_last_add = |sys: &FakeSys| {
        let ip = cmds(sys, "run: /sbin/ip addr");
        let add = ip.iter().rposition(|c| c.contains("addr add")).unwrap();
        ip[add + 1..].to_vec()
    };
    let one_iface = || Config {
        home_iface: "wlan0".into(),
        ..Config::default()
    };
    let at_home = |sys: &Arc<FakeSys>| {
        let n = netd(sys, one_iface());
        n.start();
        n.home_set("Home Net", "correct horse battery", true)
            .unwrap();
        n.set_mode(netd::state::Mode::Home).unwrap();
        sys.clear_log();
        n
    };
    let up = |sys: &FakeSys, n: &Netd| {
        assert_eq!(n.status()["hotspot"]["state"], "up");
        assert_eq!(running(sys, "/usr/sbin/hostapd"), 1);
        assert_eq!(running(sys, "/usr/sbin/wpa_supplicant"), 0);
        assert!(after_last_add(sys).is_empty(), "{:?}", after_last_add(sys));
    };

    let sys = camera(false);
    let n = at_home(&sys);
    n.rotate(5, "forget_all").unwrap();
    sys.advance(1);
    n.home_clear(5).unwrap();
    sys.advance(4);
    n.tick();
    sys.advance(1);
    n.tick();
    up(&sys, &n);
    assert_eq!(cmds(&sys, "spawn: /usr/sbin/hostapd").len(), 1);

    // No plan worked before home mode: the hotspot is due for another try within the delay.
    let sys = camera(false);
    sys.on("/usr/sbin/hostapd /run/netd/hostapd.conf", |_| {
        CmdOutput::failure(1, "no")
    });
    let n = at_home(&sys);
    sys.on_ok("/usr/sbin/hostapd /run/netd/hostapd.conf", "");
    sys.advance(60);
    n.home_clear(5).unwrap();
    n.tick();
    sys.advance(5);
    n.tick();
    up(&sys, &n);
}

/// Twice in a row: two new passphrases, and hostapd restarts once, with the last one.
#[test]
fn two_rotations_in_a_row_leave_the_last_passphrase() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    sys.clear_log();
    let a = n.rotate(5, "forget_all").unwrap();
    sys.advance(3);
    let b = n.rotate(5, "forget_all").unwrap();
    assert_ne!(a["passphrase"], b["passphrase"]);
    assert_eq!(b["generation"], 3);
    sys.advance(3);
    n.tick();
    assert!(cmds(&sys, "spawn:").is_empty(), "the second delay counts");
    sys.advance(2);
    n.tick();
    assert_eq!(cmds(&sys, "spawn: /usr/sbin/hostapd").len(), 1);
    assert_eq!(
        conf_value(&sys, "wpa_passphrase").as_deref(),
        b["passphrase"].as_str()
    );
}

/// While netd is busy (a hostapd that takes long to start) `rotate` answers `busy` in time and
/// changes nothing, also not later: camweb tells the owner that the password did not change.
#[test]
fn a_busy_netd_refuses_a_rotation_instead_of_doing_it_late() {
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    let before = n.hotspot();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (at, started) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new((at, wait));
    sys.on("/usr/sbin/hostapd /run/netd/hostapd.conf", move |_| {
        let g = gate.lock().unwrap();
        let _ = g.0.send(());
        let _ = g.1.recv();
        CmdOutput::success("")
    });
    sys.crash("/usr/sbin/hostapd");
    let n2 = n.clone();
    let restart = std::thread::spawn(move || n2.tick());
    started.recv().unwrap();
    let t = std::time::Instant::now();
    assert_eq!(n.rotate(5, "forget_all").unwrap_err().0, "busy");
    assert_eq!(n.home_clear(5).unwrap_err().0, "busy");
    assert!(t.elapsed() < 2 * netd::daemon::BUSY_AFTER + Duration::from_secs(1));
    drop(go);
    restart.join().unwrap();
    assert_eq!(n.hotspot()["passphrase"], before["passphrase"]);
    assert_eq!(n.hotspot()["generation"], before["generation"]);
}

/// The debug image's lab access point (`home_set` with `persist: false`, dtt-debug-lab) runs
/// but never reaches state.json, whatever else saves the state meanwhile, so a release image
/// flashed later does not join it.
#[test]
fn home_set_without_persist_runs_but_is_never_saved() {
    let state = |sys: &FakeSys| {
        serde_json::from_str::<Value>(&sys.get_string("/data/netd/state.json").unwrap()).unwrap()
    };
    let sys = camera(true);
    sys.on_ok("/usr/sbin/iw dev wlan0 interface add", "");
    let n = netd(&sys, Config::default());
    n.start();
    // The owner's own home network, saved as before.
    n.home_set("Owner Home", "correct horse battery", true)
        .unwrap();
    assert_eq!(state(&sys)["home"]["ssid"], "Owner Home");

    // Over the socket, as dtt-debug-lab sends it.
    let path = socket_path("lab");
    let l = netd::ipc::bind(&path, 0o600).unwrap();
    let n2 = n.clone();
    std::thread::spawn(move || netd::ipc::serve(n2, l, Arc::new(AtomicBool::new(false))));
    let mut c = Client::connect(&path);
    let r = c.send(json!({"v": 1, "cmd": "home_set", "ssid": "Lab AP", "passphrase": "lab passphrase", "persist": false}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["home"]["ssid"], "Lab AP");
    assert_eq!(n.status()["home"]["ssid"], "Lab AP", "it runs");
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant -i wlan1"), 1);
    let wpa = sys.get_string("/run/netd/wpa_supplicant.conf").unwrap();
    assert!(
        wpa.contains(
            &"Lab AP"
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    );
    assert_eq!(state(&sys)["home"]["ssid"], "Owner Home", "not saved");
    // Saves for other reasons keep the saved home network, not the lab one.
    assert_eq!(
        c.send(json!({"v": 1, "cmd": "mode", "mode": "hotspot"}))["ok"],
        true
    );
    n.rotate(0, "api").unwrap();
    let st = state(&sys);
    assert_eq!(st["home"]["ssid"], "Owner Home");
    assert_eq!(st["generation"], 2, "the rotation itself is saved");
    assert!(
        !sys.get_string("/data/netd/state.json")
            .unwrap()
            .contains("lab passphrase")
    );
    // A restart (the next image) has only the saved network.
    let n3 = netd(&sys, Config::default());
    assert_eq!(n3.status()["home"]["ssid"], "Owner Home");

    // An older debug image saved the lab network: the next lab run removes that copy, and
    // home mode is never saved without a saved home network to run it on.
    let sys = camera(false);
    let cfg = || Config {
        home_iface: "wlan0".into(),
        ..Config::default()
    };
    let n = netd(&sys, cfg());
    n.start();
    n.home_set("Lab AP", "lab passphrase", true).unwrap();
    n.home_set("Lab AP", "lab passphrase", false).unwrap();
    assert!(state(&sys)["home"].is_null(), "{}", state(&sys));
    n.set_mode(netd::state::Mode::Home).unwrap();
    assert_eq!(n.status()["mode"], "home", "runs in home mode");
    assert_eq!(state(&sys)["mode"], "hotspot", "but does not save it");
    // A persistent home_set afterwards is saved as usual.
    n.home_set("Owner Home", "correct horse battery", true)
        .unwrap();
    assert_eq!(state(&sys)["home"]["ssid"], "Owner Home");
    assert_eq!(state(&sys)["mode"], "home");
    // And home_clear clears both.
    n.home_set("Lab AP", "lab passphrase", false).unwrap();
    n.home_clear(0).unwrap();
    assert!(state(&sys)["home"].is_null());
    assert!(netd(&sys, cfg()).status()["home"]["ssid"].is_null());
}

#[test]
fn firewall_is_applied_when_netfilter_exists() {
    let sys = camera(false);
    let table = netfilter(&sys);
    let n = netd(&sys, Config::default());
    n.start();
    assert_eq!(n.status()["firewall"]["state"], "applied");
    let t = table.lock().unwrap().clone();
    assert!(t.contains("-A INPUT -i wlan0 -j dtt-wlan0"));
    assert!(t.contains("-A dtt-wlan0 -p tcp -m tcp --dport 8080 -j ACCEPT"));
    assert!(!t.contains("--dport 554"));
    assert!(!t.contains("--dport 80 "));
    assert!(t.contains("-A dtt-wlan0 -j DROP"));
}

#[test]
fn single_interface_home_mode_stops_the_hotspot() {
    let sys = camera(false);
    let cfg = Config {
        home_iface: "wlan0".into(),
        ..Config::default()
    };
    let n = netd(&sys, cfg);
    n.start();
    assert_eq!(n.status()["capabilities"]["concurrent_home"], false);
    assert!(
        n.set_mode(netd::state::Mode::Home).is_err(),
        "no home network yet"
    );
    let h = n
        .home_set("Home Net", "correct horse battery", true)
        .unwrap();
    assert_eq!(h["configured"], true);
    assert_eq!(h["running"], false, "hotspot mode: not joined yet");
    assert!(
        sys.get_string("/data/netd/state.json")
            .unwrap()
            .contains("Home Net")
    );

    n.set_mode(netd::state::Mode::Home).unwrap();
    assert_eq!(running(&sys, "/usr/sbin/hostapd"), 0);
    assert_eq!(running(&sys, "/usr/sbin/udhcpd"), 0);
    assert_eq!(n.status()["hotspot"]["state"], "down");
    let sup = cmds(&sys, "spawn: /usr/sbin/wpa_supplicant");
    assert_eq!(
        sup,
        vec![
            "spawn: /usr/sbin/wpa_supplicant -i wlan0 -D nl80211 -c /run/netd/wpa_supplicant.conf"
        ]
    );
    let wpa = sys.get_string("/run/netd/wpa_supplicant.conf").unwrap();
    assert!(wpa.contains("pairwise=CCMP"));
    assert_eq!(sys.mode("/run/netd/wpa_supplicant.conf"), Some(0o600));

    n.set_mode(netd::state::Mode::Hotspot).unwrap();
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant"), 0);
    assert_eq!(running(&sys, "/usr/sbin/hostapd"), 1);

    // Clearing the home network in home mode goes back to the hotspot.
    n.set_mode(netd::state::Mode::Home).unwrap();
    n.home_clear(0).unwrap();
    assert_eq!(n.status()["mode"], "hotspot");
    assert_eq!(n.status()["hotspot"]["state"], "up");
}

#[test]
fn concurrent_home_wifi_answers_mdns_only_there() {
    let sys = camera(true);
    let addr = Arc::new(std::sync::Mutex::new(String::new()));
    let a = addr.clone();
    sys.on("/sbin/ip -4 -o addr show dev wlan1", move |_| {
        CmdOutput::success(a.lock().unwrap().clone())
    });
    sys.on_ok("/usr/sbin/iw dev wlan0 interface add", "");
    let n = netd(&sys, Config::default());
    n.set_mdns_bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
    n.start();
    // On demand: no home network configured, no station interface and no wpa_supplicant or
    // udhcpc, although the driver could run them beside the hotspot.
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant"), 0);
    assert_eq!(running(&sys, "/sbin/udhcpc"), 0);
    assert!(cmds(&sys, "run: /usr/sbin/iw dev wlan0 interface add").is_empty());
    n.home_set("Home", "correct horse battery", true).unwrap();
    assert_eq!(n.status()["capabilities"]["concurrent_home"], true);
    assert_eq!(
        running(&sys, "/usr/sbin/hostapd"),
        1,
        "the hotspot stays up"
    );
    assert!(
        cmds(
            &sys,
            "run: /usr/sbin/iw dev wlan0 interface add wlan1 type managed"
        )
        .len()
            == 1
    );
    assert_eq!(running(&sys, "/usr/sbin/wpa_supplicant -i wlan1"), 1);

    n.tick();
    assert!(n.mdns_local().is_none(), "no address yet: no mDNS");
    *addr.lock().unwrap() =
        "3: wlan1    inet 127.0.0.1/8 brd 127.255.255.255 scope global wlan1\n".into();
    n.tick();
    let local = n.mdns_local().expect("mDNS on the home address");
    assert_eq!(n.status()["home"]["ip"], "127.0.0.1");

    // A query for dashcam.local (legacy unicast) gets the home address.
    let q = [
        0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 7, b'd', b'a', b's', b'h', b'c', b'a', b'm', 5,
        b'l', b'o', b'c', b'a', b'l', 0, 0, 1, 0, 1,
    ];
    let c = UdpSocket::bind("127.0.0.1:0").unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    c.send_to(&q, local).unwrap();
    let mut buf = [0u8; 512];
    let (len, _) = c.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..2], &[0x12, 0x34]);
    assert_eq!(&buf[len - 4..len], &[127, 0, 0, 1]);

    // Leaving home Wi-Fi stops mDNS.
    addr.lock().unwrap().clear();
    n.tick();
    assert!(n.mdns_local().is_none());
}

// ---------------------------------------------------------------------- socket

struct Client {
    w: UnixStream,
    r: BufReader<UnixStream>,
}

impl Client {
    fn connect(path: &PathBuf) -> Client {
        let s = UnixStream::connect(path).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Client {
            w: s.try_clone().unwrap(),
            r: BufReader::new(s),
        }
    }

    fn send_raw(&mut self, line: &str) -> Value {
        self.w.write_all(line.as_bytes()).unwrap();
        self.w.write_all(b"\n").unwrap();
        self.read()
    }

    fn send(&mut self, v: Value) -> Value {
        self.send_raw(&v.to_string())
    }

    fn read(&mut self) -> Value {
        let mut l = String::new();
        self.r.read_line(&mut l).unwrap();
        serde_json::from_str(&l).unwrap_or_else(|e| panic!("{e}: {l:?}"))
    }
}

fn socket_path(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("netd-t-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join("s")
}

#[test]
fn socket_contract() {
    use std::os::unix::fs::PermissionsExt as _;
    let sys = camera(false);
    let n = netd(&sys, Config::default());
    n.start();
    let path = socket_path("contract");
    let l = netd::ipc::bind(&path, 0o600).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        netd::ipc::bind(&path, 0o600).is_err(),
        "a second netd refuses to start"
    );
    let n2 = n.clone();
    std::thread::spawn(move || netd::ipc::serve(n2, l, Arc::new(AtomicBool::new(false))));

    let mut c = Client::connect(&path);
    let h = c.send(json!({"v": 1, "id": 7, "cmd": "hotspot"}));
    assert_eq!(
        (h["v"].as_u64(), h["id"].as_u64(), h["ok"].as_bool()),
        (Some(1), Some(7), Some(true))
    );
    let hs = &h["hotspot"];
    for k in [
        "ssid",
        "bssid",
        "passphrase",
        "security",
        "band",
        "channel",
        "address",
        "port",
        "generation",
        "state",
    ] {
        assert!(hs.get(k).is_some(), "hotspot.{k} missing: {hs}");
    }
    assert_eq!(hs["port"], 8080);
    assert_eq!(hs["address"], "192.168.1.1");
    let old = hs["passphrase"].as_str().unwrap().to_string();

    let st = c.send(json!({"v": 1, "id": "s", "cmd": "status"}));
    assert_eq!(st["id"], "s");
    assert!(
        !st.to_string().contains(&old),
        "status carries no passphrase"
    );

    // Errors.
    let e = |v: &Value| v["error"]["code"].as_str().unwrap().to_string();
    assert_eq!(e(&c.send_raw("not json")), "bad_request");
    assert_eq!(e(&c.send(json!({"v": 2, "cmd": "hotspot"}))), "bad_request");
    assert_eq!(e(&c.send(json!({"v": 1}))), "bad_request");
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "reboot"}))),
        "unknown_command"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "rotate", "apply_in_s": 61}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "home_clear", "apply_in_s": 61}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "rotate", "reason": "x"}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "home_set", "ssid": "x"}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "home_set", "ssid": "x", "passphrase": "short"}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "home_set", "ssid": "Lab", "passphrase": "correct horse", "persist": "no"}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "mode", "mode": "home"}))),
        "invalid_value"
    );
    assert_eq!(
        e(&c.send(json!({"v": 1, "cmd": "mode", "mode": "off"}))),
        "invalid_value"
    );

    // Events: a second connection subscribes.
    let mut sub = Client::connect(&path);
    let ok = sub.send(json!({"v": 1, "id": 1, "cmd": "subscribe"}));
    assert_eq!(ok["ok"], true);
    std::thread::sleep(Duration::from_millis(200)); // let the server register the subscriber

    let r =
        c.send(json!({"v": 1, "id": 8, "cmd": "rotate", "apply_in_s": 0, "reason": "forget_all"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["apply_in_s"], 0);
    let new = r["hotspot"]["passphrase"].as_str().unwrap().to_string();
    assert_ne!(new, old);
    assert_eq!(r["hotspot"]["generation"], 2);
    assert_eq!(
        conf_value(&sys, "wpa_passphrase").as_deref(),
        Some(new.as_str())
    );

    let rotated = sub.read();
    assert_eq!(
        (
            rotated["v"].as_u64(),
            rotated["event"].as_str(),
            rotated["reason"].as_str()
        ),
        (Some(1), Some("hotspot"), Some("rotated"))
    );
    let mut seen = vec![rotated.clone()];
    while seen.last().unwrap()["reason"] != "applied" {
        seen.push(sub.read());
    }
    for ev in &seen {
        let t = ev.to_string();
        assert!(
            !t.contains(&new) && !t.contains(&old),
            "event with a passphrase: {t}"
        );
    }

    // Oversized line: answered with too_large, then closed.
    let mut big = Client::connect(&path);
    let line = format!(
        "{{\"v\":1,\"cmd\":\"hotspot\",\"x\":\"{}\"}}",
        "a".repeat(5000)
    );
    assert_eq!(e(&big.send_raw(&line)), "too_large");

    // `netd ctl` client.
    let v = netd::ipc::request(&path, &json!({"v": 1, "cmd": "hotspot"})).unwrap();
    assert_eq!(v["hotspot"]["passphrase"], new.as_str());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
