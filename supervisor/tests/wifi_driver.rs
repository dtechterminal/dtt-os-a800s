//! `dtt-wifi-driver`'s `ssv_cfg`, run in `sh`: the vendor ssv6x5x config with a receive
//! aggregation window of one frame (CAMERA-ISSUES A58) and the settings for sending clips.

use std::process::Command;

const OURS: &str = "max_rx_aggr_size = 1\ntx_page_threshold = 192\nfw_tx_waitnum = 10\n";

fn script() -> String {
    let p = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/usr/sbin/dtt-wifi-driver"
    );
    std::fs::read_to_string(p).unwrap()
}

/// The `ssv_cfg` function, cut from the script between its markers.
fn ssv_cfg() -> String {
    let s = script();
    let a = s.find("# BEGIN ssv_cfg\n").unwrap();
    let b = s.find("# END ssv_cfg\n").unwrap();
    s[a..b].to_string()
}

fn run(vendor: &str) -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dtt-wifi-driver-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let (v, o) = (d.join("vendor.cfg"), d.join("out.cfg"));
    std::fs::write(&v, vendor).unwrap();
    let st = Command::new("sh")
        .arg("-c")
        .arg(format!("{}\nssv_cfg \"$1\" \"$2\"", ssv_cfg()))
        .arg("sh")
        .arg(&v)
        .arg(&o)
        .status()
        .unwrap();
    assert!(st.success());
    let out = std::fs::read_to_string(&o).unwrap();
    std::fs::remove_dir_all(&d).unwrap();
    out
}

#[test]
fn the_vendor_config_gets_our_settings() {
    // The camera's file (21 Dec 2026): a comment banner and two settings.
    let vendor = "####\n# ssv6x5x\n####\nvolt_regulator = 1\nuse_wpa2_only = 1\n";
    assert_eq!(run(vendor), format!("{vendor}{OURS}"));
}

#[test]
fn vendor_lines_for_our_settings_are_replaced_and_others_kept() {
    let vendor = "max_rx_aggr_size = 64\n  max_rx_aggr_size=32\ntx_page_threshold = 160\nfw_tx_waitnum=0\nhw_cap_ampdu_rx = on\nmax_rx_aggr_size_x = 1\n";
    assert_eq!(
        run(vendor),
        format!("hw_cap_ampdu_rx = on\nmax_rx_aggr_size_x = 1\n{OURS}")
    );
}

#[test]
fn an_empty_vendor_config_still_gets_the_lines() {
    assert_eq!(run(""), OURS);
}

/// The config is bound over the vendor path before wifi-driver.sh loads the driver.
#[test]
fn the_config_is_bound_before_the_driver_loads() {
    let s = script();
    let bind = s.find("mount -o bind \"$CFG\" \"$VENDOR_CFG\"").unwrap();
    let load = s.find("/bin/sh /customer/.vendor/wifi-driver.sh").unwrap();
    assert!(bind < load);
    assert!(s.contains("VENDOR_CFG=/customer/wifi/lib/ssv6x5x-wifi.cfg\n"));
    assert!(
        s.contains("\nCFG=/run/ssv6x5x-wifi.cfg\n"),
        "not in /run/dtt, where group dtt-ctl may make files"
    );
}

/// `reload`: netd is started again whatever comes of it (it is critical: left stopped, the
/// board would be reset), and the driver goes before it is loaded.
#[test]
fn a_reload_always_starts_netd_again() {
    let s = script();
    let main = &s[s.find("\nif [ \"${1:-}\" = reload ]; then\n").unwrap()..];
    let trap = main
        .find("trap 'dtt-supervisor ctl start netd > /dev/null' EXIT")
        .unwrap();
    let unload = main.find("\tunload || exit 1\n").unwrap();
    let fi = main.find("\nfi\n").unwrap();
    let load = main
        .find("/bin/sh /customer/.vendor/wifi-driver.sh")
        .unwrap();
    assert!(trap < unload && unload < fi && fi < load);
}

/// `ssv_patch` writes its six bytes at their place and nothing else, and the script loads the
/// changed copy only when both checksums are right.
#[test]
fn only_the_driver_we_know_is_changed() {
    let s = script();
    let a = s.find("# BEGIN ssv_patch\n").unwrap();
    let b = s.find("# END ssv_patch\n").unwrap();
    let f = std::env::temp_dir().join(format!("dtt-ssv-patch-{}", std::process::id()));
    std::fs::write(&f, vec![0xaa; 20_000]).unwrap();
    let st = Command::new("sh")
        .arg("-c")
        .arg(format!("{}\nssv_patch \"$1\"", &s[a..b]))
        .arg("sh")
        .arg(&f)
        .status()
        .unwrap();
    assert!(st.success());
    let mut want = vec![0xaa; 20_000];
    want[13_538..13_544].copy_from_slice(&[0x4f, 0xf0, 0x00, 0x09, 0x66, 0xe0]);
    assert!(std::fs::read(&f).unwrap() == want);
    std::fs::remove_file(&f).unwrap();
    assert!(s.contains("md5_is \"$VENDOR_KO\" \"$VENDOR_KO_MD5\" && cp "));
    assert!(s.contains("md5_is \"$KO\" \"$OUR_KO_MD5\" && mount -o bind \"$KO\" \"$VENDOR_KO\""));
    let load = s
        .find("\n/bin/sh /customer/.vendor/wifi-driver.sh\n")
        .unwrap();
    assert!(s.find("\nif bind_ko; then\n").unwrap() < load);
    assert!(load < s.find("\ndrop_ko\n").unwrap());
}
