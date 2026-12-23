//! Concurrent mode: the hotspot follows the home network's channel (CAMERA-ISSUES A29). The
//! driver runs AP and station on one channel only, so a home network elsewhere cannot be joined.

mod common;

use std::sync::{Arc, Mutex};

use common::{camera, cmds};
use netd::daemon::{Config, Netd, follow};
use netd::fake::FakeSys;
use netd::sys::CmdOutput;

const CONF: &str = "/run/netd/hostapd.conf";
const WPA: &str = "/run/netd/wpa_supplicant.conf";
/// With no phone, netd's first scan of every channel: the first link check (first tick) plus
/// QUIET_S. The grace period (GRACE_S) is shorter, so this is when the hotspot first follows.
const FIRST_SCAN_S: u64 = follow::QUIET_S + 1;

struct Cam {
    sys: Arc<FakeSys>,
    n: Arc<Netd>,
    /// What is on the air: the output of a full scan (`iw dev wlan1 scan`). The kernel's scan
    /// cache (`iw dev wlan1 scan dump`) holds only the BSSes on the hotspot's frequency, since
    /// wpa_supplicant scans only there (`scan_freq`), unless `cache` says otherwise.
    scan: Arc<Mutex<String>>,
    /// `iw dev wlan1 scan dump` output when set (entries an earlier scan left in the cache).
    cache: Arc<Mutex<Option<String>>>,
    /// Where the hotspot really runs (`iw dev wlan0 info`) when set; otherwise hostapd.conf's
    /// `channel=`.
    ap_freq: Arc<Mutex<Option<u32>>>,
    /// `iw dev wlan1 link` output.
    link: Arc<Mutex<String>>,
    /// `iw dev wlan0 station dump` output.
    stations: Arc<Mutex<String>>,
    log: Vec<String>,
}

fn answer(sys: &FakeSys, prefix: &str, init: &str) -> Arc<Mutex<String>> {
    let v = Arc::new(Mutex::new(init.to_string()));
    let c = v.clone();
    sys.on(prefix, move |_| {
        CmdOutput::success(c.lock().unwrap().clone())
    });
    v
}

/// The BSSes of `scan` output on `freq`.
fn on_freq(scan: &str, freq: u32) -> String {
    scan.split_inclusive('\n')
        .fold(Vec::<String>::new(), |mut v, l| {
            if l.starts_with("BSS ") || v.is_empty() {
                v.push(String::new());
            }
            v.last_mut().unwrap().push_str(l);
            v
        })
        .into_iter()
        .filter(|b| b.contains(&format!("\tfreq: {freq}\n")))
        .collect()
}

/// The 5 GHz channel in hostapd.conf as a frequency.
fn conf_freq(sys: &FakeSys) -> Option<u32> {
    let conf = sys.get_string(CONF)?;
    let ch: u32 = conf
        .lines()
        .find_map(|l| l.strip_prefix("channel="))?
        .parse()
        .ok()?;
    Some(if ch <= 14 {
        2407 + 5 * ch
    } else {
        5000 + 5 * ch
    })
}

/// One BSS of `iw` scan output.
fn bss(mac: &str, freq: u32, signal: i32, ssid: &str) -> String {
    format!(
        "BSS {mac}(on wlan1)\n\tlast seen: 500 ms ago\n\tfreq: {freq}\n\tsignal: {signal}.00 dBm\n\tSSID: {ssid}\n"
    )
}

impl Cam {
    /// AP + station camera, hotspot up, home network "Home" configured and not connected.
    fn new() -> Cam {
        let sys = camera(true);
        sys.on_ok("/usr/sbin/iw dev wlan0 interface add", "");
        let scan = answer(&sys, "/usr/sbin/iw dev wlan1 scan", "");
        let cache: Arc<Mutex<Option<String>>> = Arc::default();
        let ap_freq: Arc<Mutex<Option<u32>>> = Arc::default();
        let (a, c, f, w) = (
            scan.clone(),
            cache.clone(),
            ap_freq.clone(),
            Arc::downgrade(&sys),
        );
        let freq = move || {
            let set = *f.lock().unwrap();
            set.or_else(|| w.upgrade().and_then(|s| conf_freq(&s)))
        };
        let fr = freq.clone();
        sys.on("/usr/sbin/iw dev wlan1 scan dump", move |_| {
            let dump = c.lock().unwrap().clone().unwrap_or_else(|| {
                fr().map_or_else(String::new, |f| on_freq(&a.lock().unwrap(), f))
            });
            CmdOutput::success(dump)
        });
        sys.on("/usr/sbin/iw dev wlan0 info", move |_| match freq() {
            Some(f) => CmdOutput::success(format!(
                "Interface wlan0\n\ttype AP\n\twiphy 0\n\tchannel {} ({f} MHz), width: 40 MHz, center1: {} MHz\n",
                if f < 5000 { (f - 2407) / 5 } else { (f - 5000) / 5 },
                f
            )),
            None => CmdOutput::failure(1, "command failed: No such device (-19)"),
        });
        let link = answer(&sys, "/usr/sbin/iw dev wlan1 link", "Not connected.\n");
        let stations = answer(&sys, "/usr/sbin/iw dev wlan0 station dump", "");
        let n = Arc::new(Netd::new(sys.clone(), Config::default()).unwrap());
        n.start();
        n.home_set("Home", "correct horse battery", true).unwrap();
        let mut c = Cam {
            sys,
            n,
            scan,
            cache,
            ap_freq,
            link,
            stations,
            log: Vec::new(),
        };
        c.drain();
        assert_eq!(c.channel(), ("5ghz".into(), 36));
        c
    }

    fn home_on(&self, freq: u32) {
        *self.scan.lock().unwrap() = bss("11:22:33:44:55:66", freq, -50, "Home");
    }

    fn phone_on(&self) {
        *self.stations.lock().unwrap() =
            "Station 4a:11:22:33:44:55 (on wlan0)\n\tsignal: -40 dBm\n".into();
    }

    fn phone_off(&self) {
        self.stations.lock().unwrap().clear();
    }

    fn drain(&mut self) {
        self.log.extend(self.n.take_log());
    }

    /// One tick per second.
    fn run(&mut self, secs: u64) {
        for _ in 0..secs {
            self.sys.advance(1);
            self.n.tick();
        }
        self.drain();
    }

    fn channel(&self) -> (String, u64) {
        let h = self.n.status()["hotspot"].clone();
        assert_eq!(h["state"], "up", "{h}");
        (
            h["band"].as_str().unwrap().to_string(),
            h["channel"].as_u64().unwrap(),
        )
    }

    fn conf(&self, file: &str, key: &str) -> Option<String> {
        self.sys.get_string(file)?.lines().find_map(|l| {
            l.trim_start()
                .strip_prefix(&format!("{key}="))
                .map(String::from)
        })
    }

    /// Scans of every channel netd ran itself (not reads of the cache).
    fn full_scans(&self) -> usize {
        self.sys
            .log()
            .iter()
            .filter(|l| *l == "run: /usr/sbin/iw dev wlan1 scan")
            .count()
    }

    fn hostapd_starts(&self) -> usize {
        cmds(&self.sys, "spawn: /usr/sbin/hostapd").len()
    }

    fn logged(&self, needle: &str) -> usize {
        self.log.iter().filter(|l| l.contains(needle)).count()
    }

    fn running(&self, prefix: &str) -> usize {
        self.sys
            .running()
            .iter()
            .filter(|(_, l)| l.starts_with(prefix))
            .count()
    }
}

#[test]
fn home_on_40_moves_the_hotspot_to_40() {
    let mut c = Cam::new();
    // Until it moves, the station may only pick a BSS on the hotspot's channel.
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5180"));
    c.home_on(5200);
    // netd scans other channels only once the hotspot has had no phone for QUIET_S (here: since
    // netd's first look, at the first tick); before, the cache shows nothing on 36.
    c.run(follow::QUIET_S - 1);
    assert_eq!(c.channel().1, 36, "no full scan before QUIET_S");
    assert_eq!(c.full_scans(), 0);
    assert_eq!(
        c.logged("until it has had no phone for 60 s"),
        1,
        "{:?}",
        c.log
    );
    c.run(2);
    assert_eq!(c.channel(), ("5ghz".into(), 40));
    assert_eq!(c.conf(CONF, "channel").as_deref(), Some("40"));
    assert_eq!(
        c.conf(CONF, "ht_capab").as_deref(),
        Some("[HT40-][SHORT-GI-20][SHORT-GI-40]"),
        "HT40 pairing kept"
    );
    assert_eq!(c.logged("hotspot: following home network to channel 40"), 1);
    // A fresh wpa_supplicant for the new channel: no stale BSS or temporary disable.
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5200"));
    assert_eq!(c.running("/usr/sbin/wpa_supplicant -i wlan1"), 1);
    assert_eq!(c.running("/sbin/udhcpc -f -i wlan1"), 1);
    assert_eq!(
        c.logged("home: restarting wpa_supplicant (the hotspot moved)"),
        1,
        "{:?}",
        c.log
    );
    let st = c.n.status();
    assert_eq!(st["home"]["channel"], 40);
    assert!(st["capabilities"]["concurrent_blocked"].is_null());

    // The station joins: nothing else happens.
    *c.link.lock().unwrap() =
        "Connected to 11:22:33:44:55:66 (on wlan1)\n\tSSID: Home\n\tfreq: 5200\n".into();
    c.sys.clear_log();
    c.run(600);
    assert_eq!(c.hostapd_starts(), 0);
    assert!(cmds(&c.sys, "run: /usr/sbin/iw dev wlan1 scan").is_empty());
}

#[test]
fn home_on_dfs_100_keeps_the_hotspot_and_says_why() {
    let mut c = Cam::new();
    c.home_on(5500);
    let starts = c.hostapd_starts();
    c.run(FIRST_SCAN_S);
    assert_eq!(c.channel().1, 36);
    let b = c.n.status()["capabilities"]["concurrent_blocked"].clone();
    assert_eq!(b["channel"], 100, "{b}");
    assert_eq!(b["reason"], "dfs");
    assert_eq!(b["band"], "5ghz");
    assert_eq!(c.n.status()["home"]["channel"], 100);
    // Logged once, never moved, over many scans.
    c.run(1800);
    assert_eq!(c.channel().1, 36);
    assert_eq!(c.hostapd_starts(), starts);
    assert_eq!(
        c.logged("hotspot: not following home network to 5ghz channel 100"),
        1
    );
    assert!(c.logged("radar detection (DFS)") == 1);
    assert!(
        c.full_scans() >= 30,
        "no phone: netd scans every channel itself"
    );

    // 149 is fine for the driver but outside the FCC grant (5180-5240 MHz).
    c.home_on(5745);
    c.run(follow::SCAN_EVERY_S);
    assert_eq!(
        c.n.status()["capabilities"]["concurrent_blocked"]["reason"],
        "outside_contract"
    );
    assert_eq!(c.channel().1, 36);
}

#[test]
fn home_on_24ghz_11_moves_the_hotspot_to_24ghz_11() {
    let mut c = Cam::new();
    c.home_on(2462);
    c.run(FIRST_SCAN_S);
    assert_eq!(c.channel(), ("2.4ghz".into(), 11));
    assert_eq!(c.conf(CONF, "hw_mode").as_deref(), Some("g"));
    assert_eq!(c.conf(CONF, "channel").as_deref(), Some("11"));
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("2462"));
    assert_eq!(c.logged("following home network to channel 11 (2.4ghz"), 1);
}

#[test]
fn a_dual_band_network_on_dfs_is_followed_on_24ghz() {
    let mut c = Cam::new();
    *c.scan.lock().unwrap() = bss("11:22:33:44:55:66", 5500, -45, "Home")
        + &bss("11:22:33:44:55:67", 2437, -60, "Home")
        + &bss("aa:22:33:44:55:66", 5200, -30, "Neighbour");
    c.run(FIRST_SCAN_S);
    assert_eq!(c.channel(), ("2.4ghz".into(), 6));
}

#[test]
fn no_flapping() {
    let mut c = Cam::new();
    // Two access points of one network: one on the hotspot's channel, about as strong as the
    // other. The hotspot stays.
    *c.scan.lock().unwrap() =
        bss("11:22:33:44:55:66", 5180, -58, "Home") + &bss("11:22:33:44:55:77", 5200, -50, "Home");
    c.run(200);
    assert_eq!(c.channel().1, 36);
    assert_eq!(c.logged("following home network"), 0);

    // The router moves to 40: followed once.
    c.home_on(5200);
    c.run(follow::SCAN_EVERY_S + 1);
    assert_eq!(c.channel().1, 40);
    let starts = c.hostapd_starts();
    // ...and at once to 44: at most one move per MOVE_EVERY_S.
    c.home_on(5220);
    c.run(follow::MOVE_EVERY_S - follow::SCAN_EVERY_S - 5);
    assert_eq!(c.channel().1, 40);
    assert_eq!(c.hostapd_starts(), starts);
    assert_eq!(c.logged("waiting (at most one move per"), 1, "{:?}", c.log);
    c.run(follow::SCAN_EVERY_S + 10);
    assert_eq!(c.channel().1, 44);
    assert_eq!(c.logged("following home network"), 2);
}

/// With a phone on the hotspot netd scans nothing itself and goes by the kernel's scan cache.
/// Here the cache holds the home network on 40 (as an earlier scan can leave it): the phone
/// keeps its hotspot for PHONE_WAIT_S of home Wi-Fi failing, then the hotspot moves.
#[test]
fn a_phone_on_the_hotspot_delays_the_move() {
    let mut c = Cam::new();
    c.phone_on();
    c.home_on(5200);
    *c.cache.lock().unwrap() = Some(bss("11:22:33:44:55:66", 5200, -50, "Home"));
    c.run(follow::PHONE_WAIT_S - 30);
    assert_eq!(c.channel().1, 36, "the phone app keeps its hotspot");
    assert_eq!(c.logged("a phone is on the hotspot"), 1);
    assert_eq!(c.full_scans(), 0, "no scan of other channels with a phone");
    c.run(follow::SCAN_EVERY_S + 30);
    assert_eq!(c.channel().1, 40, "home Wi-Fi failing for 10 min wins");
    assert_eq!(c.full_scans(), 0);

    // When iw cannot tell, netd assumes a phone may be there.
    let mut c = Cam::new();
    c.sys.on("/usr/sbin/iw dev wlan0 station dump", |_| {
        CmdOutput::failure(1, "no")
    });
    c.home_on(5200);
    *c.cache.lock().unwrap() = Some(bss("11:22:33:44:55:66", 5200, -50, "Home"));
    c.run(follow::GRACE_S + follow::SCAN_EVERY_S);
    assert_eq!(c.channel().1, 36);
    assert_eq!(c.logged("phones on the hotspot unknown"), 1);
    assert_eq!(c.logged("its station list cannot be read"), 1);
    assert_eq!(c.full_scans(), 0);
}

/// CAMERA-ISSUES A57: a phone streams live video over the hotspot. Nothing of netd's takes
/// the radio off the hotspot's channel: wpa_supplicant scans only the hotspot's frequency, and
/// netd never scans other channels itself, however long the home network stays out of reach
/// (the car). Once the phone has been gone for QUIET_S, netd scans every channel again and
/// follows the home network.
#[test]
fn a_phone_keeps_every_scan_on_the_hotspots_channel() {
    let mut c = Cam::new();
    c.phone_on();
    // On-channel only, for every scan wpa_supplicant makes.
    assert_eq!(c.conf(WPA, "scan_freq").as_deref(), Some("5180"));
    assert!(
        c.sys
            .get_string(WPA)
            .unwrap()
            .contains("ap_scan=1\nfreq_list=5180\nnetwork={"),
        "the global freq_list (scheduled scans) too"
    );
    c.home_on(5200);
    c.run(3600);
    assert_eq!(c.full_scans(), 0, "{:?}", c.log);
    assert_eq!(c.channel().1, 36);
    assert_eq!(
        c.logged("home: scans stay on the hotspot's 5180 MHz (a phone is connected to it)"),
        1
    );
    assert_eq!(
        c.logged("restarting wpa_supplicant"),
        0,
        "the phone's hotspot stays as it is"
    );
    assert_eq!(c.conf(WPA, "scan_freq").as_deref(), Some("5180"));

    // The phone leaves: full scans resume after QUIET_S, not before.
    c.phone_off();
    c.run(follow::QUIET_S - follow::LINK_EVERY_S);
    assert_eq!(c.full_scans(), 0);
    assert_eq!(c.channel().1, 36);
    c.run(2 * follow::LINK_EVERY_S);
    assert_eq!(c.full_scans(), 1);
    assert_eq!(c.logged("home: no phone on the hotspot for 60 s"), 1);
    assert_eq!(c.channel().1, 40);
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5200"));
    assert_eq!(c.conf(WPA, "scan_freq").as_deref(), Some("5200"));

    // No phone and no home network in reach: full scans, at most one per SCAN_EVERY_S.
    *c.scan.lock().unwrap() = String::new();
    c.sys.clear_log();
    c.run(10 * follow::SCAN_EVERY_S);
    assert!((9..=11).contains(&c.full_scans()), "{}", c.full_scans());

    // A phone joins: the scans stop at once.
    c.phone_on();
    c.run(follow::LINK_EVERY_S);
    c.sys.clear_log();
    c.run(1800);
    assert_eq!(c.full_scans(), 0);
}

/// Bug 2 of CAMERA-ISSUES A57, as found on the owner's camera: hostapd.conf says channel 36
/// with [HT40+], but hostapd made 40 the primary (the home network beacons on 40), so the
/// hotspot runs at 5200 MHz. wpa_supplicant must follow where the hotspot runs, not the
/// configured channel, and without touching hostapd (the phone stays connected).
#[test]
fn wpa_supplicant_follows_where_the_hotspot_really_runs() {
    let mut c = Cam::new();
    c.phone_on();
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5180"));
    *c.ap_freq.lock().unwrap() = Some(5200);
    c.home_on(5200);
    let starts = c.hostapd_starts();
    c.run(follow::LINK_EVERY_S + 1);
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5200"));
    assert_eq!(c.conf(WPA, "scan_freq").as_deref(), Some("5200"));
    assert_eq!(
        c.logged(
            "home: restarting wpa_supplicant (the hotspot is now at 5200 MHz, wpa_supplicant was set to 5180 MHz)"
        ),
        1,
        "{:?}",
        c.log
    );
    assert_eq!(
        c.logged("hotspot: runs on channel 40 (5200 MHz), not the configured 36 (5180 MHz)"),
        1
    );
    assert_eq!(c.running("/usr/sbin/wpa_supplicant -i wlan1"), 1);
    assert_eq!(c.hostapd_starts(), starts, "the hotspot is left alone");
    // Once: the new wpa_supplicant matches.
    c.run(follow::STUCK_S - 30);
    assert_eq!(c.logged("restarting wpa_supplicant"), 1);
    assert_eq!(c.full_scans(), 0);
    // The station joins on 5200.
    *c.link.lock().unwrap() =
        "Connected to 11:22:33:44:55:66 (on wlan1)\n\tSSID: Home\n\tfreq: 5200\n".into();
    c.run(600);
    assert_eq!(c.logged("restarting wpa_supplicant"), 1);
    assert_eq!(c.hostapd_starts(), starts);
    assert_eq!(c.n.status()["home"]["channel"], 40);

    // Without a phone the same: the home network is on the channel the hotspot runs on, so
    // it stays there (no move to "40", which would restart hostapd for nothing).
    let mut c = Cam::new();
    *c.ap_freq.lock().unwrap() = Some(5200);
    c.home_on(5200);
    let starts = c.hostapd_starts();
    // The first link check restarts wpa_supplicant (5180 → 5200); the quiet clock starts at
    // the next one.
    c.run(FIRST_SCAN_S + follow::LINK_EVERY_S + 5);
    assert_eq!(c.full_scans(), 1, "it looked at every channel");
    assert_eq!(c.conf(WPA, "scan_freq").as_deref(), Some("5200"));
    assert_eq!(c.hostapd_starts(), starts);
    assert_eq!(c.logged("following home network"), 0);
    assert_eq!(c.n.status()["home"]["channel"], 40);
}

/// Every change of the hotspot's frequency that netd makes itself restarts wpa_supplicant on
/// the new one in the same tick: a fallback after hostapd died 3 times. A restart on the same
/// channel (a passphrase rotation) leaves it alone.
#[test]
fn a_hotspot_fallback_restarts_wpa_supplicant_at_once() {
    let mut c = Cam::new();
    c.phone_on();
    let sys = c.sys.clone();
    let sups = || cmds(&sys, "spawn: /usr/sbin/wpa_supplicant").len();
    let before = sups();
    c.n.rotate(0, "api").unwrap();
    c.run(follow::LINK_EVERY_S * 3);
    assert_eq!(sups(), before, "same channel: no restart");
    for _ in 0..3 {
        c.sys.crash("/usr/sbin/hostapd");
        c.sys.advance(1);
        c.n.tick();
    }
    c.drain();
    assert_eq!(c.channel().1, 40, "{:?}", c.log);
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5200"));
    assert_eq!(c.conf(WPA, "scan_freq").as_deref(), Some("5200"));
    assert_eq!(sups(), before + 1);
    assert_eq!(
        c.logged("home: restarting wpa_supplicant (the hotspot is now at 5200 MHz"),
        1
    );
}

/// CAMERA-ISSUES A48: the app sets the camera's time right after it connects (+5.5 h on the
/// owner's camera). The phone wait and every other interval run on the clock that never
/// jumps, so the hotspot stays put and the phone stays connected.
#[test]
fn setting_the_time_does_not_cut_the_phone_wait_short() {
    use netd::sys::Sys as _;
    let mut c = Cam::new();
    c.phone_on();
    c.home_on(5200);
    *c.cache.lock().unwrap() = Some(bss("11:22:33:44:55:66", 5200, -50, "Home"));
    c.run(follow::SCAN_EVERY_S + 5);
    assert_eq!(c.logged("a phone is on the hotspot"), 1);
    // The phone app's time sync: the wall clock jumps 5 h 30 min ahead (and then back).
    let wall = c.sys.now_unix();
    c.sys.set_wall(wall + 5 * 3600 + 1800);
    c.run(follow::SCAN_EVERY_S + 5);
    assert_eq!(c.channel().1, 36, "a wall-clock jump must not end the wait");
    c.sys.set_wall(wall);
    c.run(follow::SCAN_EVERY_S + 5);
    assert_eq!(c.channel().1, 36);
    assert_eq!(c.logged("following home network"), 0);
    // The wait itself still ends on time.
    c.run(follow::PHONE_WAIT_S);
    assert_eq!(c.channel().1, 40);
}

#[test]
fn a_channel_hostapd_fails_on_falls_back_and_is_not_retried_soon() {
    let mut c = Cam::new();
    let s = Arc::downgrade(&c.sys);
    c.sys
        .on("/usr/sbin/hostapd /run/netd/hostapd.conf", move |_| {
            let conf = s
                .upgrade()
                .and_then(|s| s.get_string(CONF))
                .unwrap_or_default();
            if conf.contains("\nchannel=40\n") {
                CmdOutput::failure(1, "nl80211: Could not set channel for kernel driver")
            } else {
                CmdOutput::success("")
            }
        });
    c.home_on(5200);
    c.run(FIRST_SCAN_S);
    assert_eq!(c.channel().1, 36, "back on the usual order");
    let b = c.n.status()["capabilities"]["concurrent_blocked"].clone();
    assert_eq!(
        (b["channel"].as_u64(), b["reason"].as_str()),
        (Some(40), Some("hostapd_failed"))
    );
    assert_eq!(c.conf(WPA, "freq_list").as_deref(), Some("5180"));
    let starts = c.hostapd_starts();
    c.run(follow::FAILED_BACKOFF_S - 100);
    assert_eq!(
        c.hostapd_starts(),
        starts,
        "not retried within the back-off"
    );
    assert_eq!(c.logged("hostapd failed there"), 1);
    c.run(200);
    assert!(
        c.hostapd_starts() > starts,
        "tried again after the back-off"
    );
    assert_eq!(c.channel().1, 36);
}

#[test]
fn a_station_stuck_on_the_right_channel_gets_a_fresh_wpa_supplicant() {
    let mut c = Cam::new();
    c.home_on(5180);
    c.run(follow::STUCK_S - 10);
    assert_eq!(c.logged("home: restarting wpa_supplicant"), 0);
    c.run(follow::SCAN_EVERY_S);
    assert_eq!(c.logged("but the station has not joined"), 1);
    c.run(follow::KICK_EVERY_S - follow::SCAN_EVERY_S);
    assert_eq!(c.logged("but the station has not joined"), 1, "bounded");
    assert_eq!(c.channel().1, 36);
    assert_eq!(c.running("/usr/sbin/wpa_supplicant -i wlan1"), 1);
}

#[test]
fn hotspot_only_and_single_interface_are_unchanged() {
    // AP + station driver, no home network: no scans, no link checks, hotspot stays on 36.
    let sys = camera(true);
    let n = Netd::new(sys.clone(), Config::default()).unwrap();
    n.start();
    sys.clear_log();
    for _ in 0..600 {
        sys.advance(1);
        n.tick();
    }
    assert!(cmds(&sys, "run: /usr/sbin/iw").is_empty());
    assert!(cmds(&sys, "spawn:").is_empty());
    let st = n.status();
    assert_eq!(st["hotspot"]["channel"], 36);
    assert!(st["capabilities"]["concurrent_blocked"].is_null());
    assert!(st["home"].get("channel").is_none());

    // One interface: home Wi-Fi configured but not concurrent; nothing follows either.
    let sys = camera(false);
    let n = Netd::new(
        sys.clone(),
        Config {
            home_iface: "wlan0".into(),
            ..Config::default()
        },
    )
    .unwrap();
    n.start();
    n.home_set("Home", "correct horse battery", true).unwrap();
    sys.clear_log();
    for _ in 0..600 {
        sys.advance(1);
        n.tick();
    }
    assert!(cmds(&sys, "run: /usr/sbin/iw").is_empty());
    assert_eq!(n.status()["hotspot"]["channel"], 36);
}
