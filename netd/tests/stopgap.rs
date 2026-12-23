//! The Phase 1 stopgap against a fake stock camera with the 350d autorun.

#![cfg(feature = "stopgap")]

use std::path::Path;
use std::sync::{Arc, Mutex};

use netd::fake::FakeSys;
use netd::passphrase;
use netd::stopgap::{self, Outcome, StopgapConfig};
use netd::sys::{CmdOutput, Sys as _};

const APKAP: &[u8] = b"#!/bin/sh\n# stand-in for the 350d ApkAp.sh\nstart_ap() { :; }\n";
const CFG: &str = "/mnt/mmc/config.txt";
const SAVED: &str = "/data/dtt-net/hotspot.json";

fn config() -> StopgapConfig {
    let mut c = StopgapConfig::new(Path::new("/mnt/mmc"), Path::new("/data/dtt-net"));
    c.known = vec![(stopgap::sha256_hex(APKAP), "test build".into())];
    c
}

/// The 350d firmware, the stopgap enabled, a config.txt with the stock passphrase.
fn camera() -> FakeSys {
    let sys = FakeSys::new();
    sys.put(stopgap::APKAP, APKAP);
    sys.put(stopgap::CFG_COMMON, "cfg_get() { :; }\n");
    sys.put("/mnt/mmc/dtt-net/ENABLE", "");
    sys.put(
        CFG,
        "wifi_mode=AP\r\nwifi_ap_ssid=70mai_A800S\r\nwifi_ap_pass=12345678\r\ntelnet=0\r\n",
    );
    sys
}

fn cfg_pass(sys: &FakeSys) -> Option<String> {
    stopgap::config_value(&sys.get_string(CFG)?, "wifi_ap_pass")
}

fn skipped(o: &Outcome) -> bool {
    matches!(o, Outcome::Skipped(_))
}

fn no_secret_in(rep: &stopgap::Report, sys: &FakeSys) {
    let Some(p) = cfg_pass(sys) else { return };
    let all = format!("{:?} {:?} {:?}", rep.log, rep.s1, rep.s2);
    assert!(!all.contains(&p), "the passphrase is in the report: {all}");
}

#[test]
fn disabled_without_enable_touches_nothing() {
    let sys = camera();
    let _ = sys.remove(Path::new("/mnt/mmc/dtt-net/ENABLE"));
    let before = sys.get(CFG);
    let rep = stopgap::run(&sys, &config());
    assert!(skipped(&rep.s1) && skipped(&rep.s2));
    assert_eq!(sys.get(CFG), before);
    assert!(sys.log().is_empty());
    assert!(sys.get(SAVED).is_none());
}

#[test]
fn unknown_firmware_changes_nothing() {
    let sys = camera();
    sys.put(stopgap::APKAP, b"#!/bin/sh\n# some other build\n");
    let before = sys.get(CFG);
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s2, Outcome::Skipped(r) if r.contains("not a known 350d build")),
        "{:?}",
        rep.s2
    );
    assert!(skipped(&rep.s1));
    assert_eq!(sys.get(CFG), before);
    assert!(sys.log().is_empty());

    // Stock firmware (no 350d scripts).
    let sys = camera();
    let _ = sys.remove(Path::new(stopgap::CFG_COMMON));
    let rep = stopgap::run(&sys, &config());
    assert!(skipped(&rep.s1) && skipped(&rep.s2));

    // The shipped list holds the two 350d builds checked offline; the stand-in is not one.
    let shipped = StopgapConfig::new(Path::new("/mnt/mmc"), Path::new("/d"));
    assert_eq!(shipped.known.len(), 2);
    let rep = stopgap::run(&camera(), &shipped);
    assert!(skipped(&rep.s2));
}

#[test]
fn s2_writes_a_per_camera_passphrase_once() {
    let sys = camera();
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s2, Outcome::Applied(_)), "{:?}", rep.s2);
    let p = cfg_pass(&sys).unwrap();
    assert!(passphrase::is_valid(&p));
    no_secret_in(&rep, &sys);
    // Only that line changed; CRLF kept; backup of the original.
    assert_eq!(
        sys.get_string(CFG).unwrap(),
        format!("wifi_mode=AP\r\nwifi_ap_ssid=70mai_A800S\r\nwifi_ap_pass={p}\r\ntelnet=0\r\n")
    );
    assert!(
        sys.get_string("/mnt/mmc/dtt-net/config.txt.before-dtt")
            .unwrap()
            .contains("wifi_ap_pass=12345678")
    );
    assert_eq!(sys.mode(SAVED), Some(0o600));
    assert!(sys.get_string(SAVED).unwrap().contains(&p));
    // No netfilter: S1 skipped, nothing run.
    assert!(
        matches!(&rep.s1, Outcome::Skipped(r) if r.contains("no netfilter")),
        "{:?}",
        rep.s1
    );
    assert!(sys.log().is_empty());

    // Next boot: hostapd not yet restarted with it.
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s2, Outcome::Pending(_)), "{:?}", rep.s2);
    assert_eq!(cfg_pass(&sys).as_deref(), Some(p.as_str()));
    // After the power-up ApkAp.sh wrote it into /tmp/hostapd.conf.
    sys.put(
        stopgap::RUNNING_HOSTAPD_CONF,
        format!("interface=wlan0\nwpa=3\nwpa_passphrase={p}\n"),
    );
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s2, Outcome::Active(_)), "{:?}", rep.s2);
    no_secret_in(&rep, &sys);
}

#[test]
fn s2_rotate_flag_makes_a_new_passphrase_once() {
    let sys = camera();
    stopgap::run(&sys, &config());
    let p1 = cfg_pass(&sys).unwrap();
    sys.put("/mnt/mmc/dtt-net/ROTATE", "");
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s2, Outcome::Applied(_)));
    let p2 = cfg_pass(&sys).unwrap();
    assert_ne!(p1, p2);
    assert!(!sys.exists(Path::new("/mnt/mmc/dtt-net/ROTATE")));
    assert!(sys.exists(Path::new("/mnt/mmc/dtt-net/ROTATE.done")));
    assert!(sys.get_string(SAVED).unwrap().contains("\"generation\":2"));
    stopgap::run(&sys, &config());
    assert_eq!(
        cfg_pass(&sys).unwrap(),
        p2,
        "rotates once, not at every boot"
    );
    // The first backup is kept (the owner's original config.txt).
    assert!(
        sys.get_string("/mnt/mmc/dtt-net/config.txt.before-dtt")
            .unwrap()
            .contains("12345678")
    );
}

#[test]
fn s2_adopts_its_passphrase_when_the_record_is_lost() {
    let sys = camera();
    stopgap::run(&sys, &config());
    let p = cfg_pass(&sys).unwrap();
    sys.remove(Path::new(SAVED)).unwrap(); // e.g. /data not persistent
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s2, Outcome::Pending(_)), "{:?}", rep.s2);
    assert_eq!(cfg_pass(&sys).unwrap(), p, "phones stay paired");
    assert!(sys.get_string(SAVED).unwrap().contains(&p));
}

#[test]
fn s2_skips_without_config_txt_or_in_station_mode() {
    let sys = camera();
    sys.remove(Path::new(CFG)).unwrap();
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s2, Outcome::Skipped(r) if r.contains("no config.txt")),
        "{:?}",
        rep.s2
    );
    assert!(sys.get(CFG).is_none(), "config.txt is not created");
    assert!(sys.get(SAVED).is_none());

    let sys = camera();
    sys.put(CFG, "wifi_mode=STA\nwifi_ap_pass=12345678\n");
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s2, Outcome::Skipped(r) if r.contains("wifi_mode=STA")),
        "{:?}",
        rep.s2
    );
    assert_eq!(cfg_pass(&sys).as_deref(), Some("12345678"));

    let sys = camera();
    sys.put("/mnt/mmc/dtt-net/ENABLE", "# owner\ns2=off\n");
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(&rep.s2, Outcome::Skipped(r) if r.contains("s2=off")));
    assert_eq!(cfg_pass(&sys).as_deref(), Some("12345678"));
}

#[test]
fn s2_on_a_read_only_card_changes_nothing() {
    let sys = camera();
    sys.deny_writes(CFG);
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s2, Outcome::Failed(r) if r.contains("unchanged")),
        "{:?}",
        rep.s2
    );
    assert_eq!(cfg_pass(&sys).as_deref(), Some("12345678"));

    let sys = camera();
    sys.deny_writes(SAVED);
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s2, Outcome::Failed(_)), "{:?}", rep.s2);
    assert_eq!(
        cfg_pass(&sys).as_deref(),
        Some("12345678"),
        "never a passphrase that is not saved"
    );
}

/// Netfilter in the kernel, iptables tools only on the card (FAT, so copied to /tmp first).
fn with_netfilter(sys: &FakeSys) -> Arc<Mutex<String>> {
    sys.put("/proc/net/ip_tables_names", "filter\n");
    sys.put("/mnt/mmc/dtt-net/bin/iptables-restore", b"\x7fELF restore");
    sys.put("/mnt/mmc/dtt-net/bin/iptables-save", b"\x7fELF save");
    let table = Arc::new(Mutex::new(String::from(
        "*filter\n:INPUT ACCEPT [0:0]\nCOMMIT\n",
    )));
    let t = table.clone();
    sys.on("/tmp/dtt-net-bin/iptables-save", move |_| {
        CmdOutput::success(t.lock().unwrap().clone())
    });
    let t = table.clone();
    sys.on("/tmp/dtt-net-bin/iptables-restore", move |c| {
        if c.args.first().map(String::as_str) != Some("--test") {
            *t.lock().unwrap() =
                String::from_utf8_lossy(c.stdin.as_deref().unwrap_or_default()).into_owned();
        }
        CmdOutput::success("")
    });
    table
}

#[test]
fn s1_blocks_everything_but_camweb_and_dhcp() {
    let sys = camera();
    let table = with_netfilter(&sys);
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s1, Outcome::Applied(_)), "{:?}", rep.s1);
    assert_eq!(sys.mode("/tmp/dtt-net-bin/iptables-restore"), Some(0o755));
    let t = table.lock().unwrap().clone();
    assert!(t.contains("-A INPUT -i wlan0 -j dtt-wlan0"));
    let accepted: Vec<&str> = t
        .lines()
        .filter(|l| l.contains("--dport") && l.ends_with("ACCEPT"))
        .collect();
    assert_eq!(
        accepted,
        vec![
            "-A dtt-wlan0 -p udp -m udp --sport 67 --dport 68 -j ACCEPT",
            "-A dtt-wlan0 -p udp -m udp --sport 68 --dport 67 -j ACCEPT",
            "-A dtt-wlan0 -p tcp -m tcp --dport 8080 -j ACCEPT",
        ]
    );
    assert!(t.ends_with("-A dtt-wlan0 -j DROP\nCOMMIT\n"));
    // Second run: already there.
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s1, Outcome::Active(_)), "{:?}", rep.s1);
}

#[test]
fn s1_keeps_owner_enabled_debug_services_open_with_a_warning() {
    let sys = camera();
    sys.put(CFG, "wifi_ap_pass=12345678\ntelnet=1\nftpd=1\n");
    let table = with_netfilter(&sys);
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(rep.s1, Outcome::Applied(_)), "{:?}", rep.s1);
    let t = table.lock().unwrap().clone();
    assert!(t.contains("--dport 23 -j ACCEPT") && t.contains("--dport 21 -j ACCEPT"));
    assert!(rep.log.iter().any(|l| l.contains("WARNING telnet=1")));
    assert!(rep.log.iter().any(|l| l.contains("WARNING ftpd=1")));
}

#[test]
fn s1_leaves_a_foreign_ruleset_alone() {
    let sys = camera();
    let table = with_netfilter(&sys);
    let foreign = "*filter\n:INPUT ACCEPT [0:0]\n-A INPUT -p tcp --dport 22 -j ACCEPT\nCOMMIT\n";
    *table.lock().unwrap() = foreign.into();
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s1, Outcome::Skipped(r) if r.contains("did not write")),
        "{:?}",
        rep.s1
    );
    assert_eq!(*table.lock().unwrap(), foreign);
    assert!(
        !sys.log()
            .iter()
            .any(|l| l.starts_with("run: /tmp/dtt-net-bin/iptables-restore"))
    );
}

#[test]
fn s1_needs_both_netfilter_and_tools() {
    let sys = camera();
    sys.put("/proc/net/ip_tables_names", "");
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s1, Outcome::Skipped(r) if r.contains("no iptables-restore")),
        "{:?}",
        rep.s1
    );

    let sys = camera();
    with_netfilter(&sys);
    sys.remove(Path::new("/proc/net/ip_tables_names")).unwrap();
    let rep = stopgap::run(&sys, &config());
    assert!(
        matches!(&rep.s1, Outcome::Skipped(r) if r.contains("no netfilter")),
        "{:?}",
        rep.s1
    );
    assert!(sys.log().is_empty());

    let sys = camera();
    with_netfilter(&sys);
    sys.put("/mnt/mmc/dtt-net/ENABLE", "s1=off\n");
    let rep = stopgap::run(&sys, &config());
    assert!(matches!(&rep.s1, Outcome::Skipped(r) if r.contains("s1=off")));
    assert!(sys.log().is_empty());
}
