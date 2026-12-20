//! `dtt-wifi-driver`'s `ssv_cfg`, run in `sh`: the vendor ssv6x5x config with receive
//! aggregation off (CAMERA-ISSUES A58).

use std::process::Command;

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
fn the_vendor_config_gets_receive_aggregation_off() {
    // The camera's file (21 Dec 2026): a comment banner and two settings.
    let vendor = "####\n# ssv6x5x\n####\nvolt_regulator = 1\nuse_wpa2_only = 1\n";
    assert_eq!(run(vendor), format!("{vendor}hw_cap_ampdu_rx = off\n"));
}

#[test]
fn a_vendor_ampdu_rx_line_is_replaced_and_others_kept() {
    let vendor =
        "hw_cap_ampdu_rx = on\n  hw_cap_ampdu_rx=on\nhw_cap_ampdu_tx = on\nhw_cap_ampdu_rx_x = 1\n";
    assert_eq!(
        run(vendor),
        "hw_cap_ampdu_tx = on\nhw_cap_ampdu_rx_x = 1\nhw_cap_ampdu_rx = off\n"
    );
}

#[test]
fn an_empty_vendor_config_still_gets_the_line() {
    assert_eq!(run(""), "hw_cap_ampdu_rx = off\n");
}

/// The config is bound over the vendor path before wifi-driver.sh loads the driver.
#[test]
fn the_config_is_bound_before_the_driver_loads() {
    let s = script();
    let bind = s.find("mount -o bind \"$CFG\" \"$VENDOR_CFG\"").unwrap();
    let load = s.find("/bin/sh /customer/.vendor/wifi-driver.sh").unwrap();
    assert!(bind < load);
    assert!(s.contains("VENDOR_CFG=/customer/wifi/lib/ssv6x5x-wifi.cfg\n"));
}
