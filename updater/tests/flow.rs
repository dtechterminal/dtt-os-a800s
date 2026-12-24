//! End to end on a file-backed camera: arm, slot install, trial boots run by a
//! U-Boot simulator, confirm, automatic fallback, anti-rollback, service scope,
//! deltas.
mod common;

use std::fs::File;

use common::*;
use dtt_updater::error::Code;
use dtt_updater::install::{BootReport, Outcome};
use dtt_updater::slots::{self, Slot};
use dtt_updater::state::StateStore;

const A_SRC: &str = "rootfs";
const B_SRC: &str = "0x5460000";

/// A camera running slot A (image `img_a`) with our boot script armed.
fn armed_cam(tag: &str, key: &ed25519_dalek::SigningKey, img_a: &[u8]) -> Cam {
    let mut cam = Cam::new(tag, key);
    cam.cmdline = "console=ttyS0".into(); // first boot: stock bootcmd, no dtt.slot
    cam.put_slot_a(img_a);
    cam.updater()
        .arm(
            img_a.len() as u64,
            &sha(img_a),
            None,
            "panic=5 console=ttyS0,115200",
        )
        .unwrap();
    cam.env.writes = 0;
    cam.cmdline = "dtt.slot=a".into();
    cam
}

fn inst(
    cam: &mut Cam,
    key: &ed25519_dalek::SigningKey,
    m: &dtt_updater::manifest::Manifest,
    p: &[Vec<u8>],
) -> Result<Outcome, dtt_updater::UpdateError> {
    let path = package(&cam.dir, key, m, p);
    install(cam, &path)
}

fn install(cam: &mut Cam, path: &std::path::Path) -> Result<Outcome, dtt_updater::UpdateError> {
    cam.updater()
        .install(&mut File::open(path).unwrap(), &mut |_, _| {})
}

#[test]
fn arm_writes_our_boot_script_once_and_keeps_the_stock_values() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = Cam::new("arm", &key);
    cam.cmdline = String::new();
    cam.put_slot_a(&img_a);
    // Wrong hash: nothing written.
    assert_eq!(
        cam.updater()
            .arm(img_a.len() as u64, &sha(b"x"), None, "panic=5")
            .unwrap_err()
            .code,
        Code::BadHash
    );
    assert_eq!(cam.env.writes, 0);
    cam.updater()
        .arm(img_a.len() as u64, &sha(&img_a), None, "panic=5")
        .unwrap();
    assert_eq!(cam.env.writes, 1);
    let env = cam.env_vars();
    assert_eq!(env["bootcmd"], slots::BOOTCMD);
    assert_eq!(env["dtt_stock_bootcmd"], STOCK_BOOTCMD);
    assert_eq!(env["bootargs"], STOCK_BOOTARGS, "bootargs untouched");
    assert_eq!(env["PackTime"], "20260204112820", "PackTime untouched");
    assert_eq!(env["dtt_slot"], "a");
    assert_eq!(env["dtt_len_a"], format!("{:#x}", img_a.len()));
    assert!(!env["dtt_args"].contains("initrd="));
    assert!(env["dtt_args"].ends_with("panic=5"));
    // Second arm is a no-op.
    cam.updater()
        .arm(img_a.len() as u64, &sha(&img_a), None, "panic=5")
        .unwrap();
    assert_eq!(cam.env.writes, 1);

    // U-Boot now boots slot A with the exact image length.
    let booted = UBoot::power_on(&mut cam.env, &|_| true).unwrap();
    assert_eq!(booted.initrd_source, A_SRC);
    assert_eq!(booted.kernel, "KERNEL");
    assert_eq!(booted.initrd_len, format!("{:#x}", img_a.len()));
    // The whole command line comes from dtt_a_bootargs (env export/import), never a command.
    assert_eq!(booted.bootargs, env["dtt_a_bootargs"]);
    assert_eq!(
        booted.bootargs,
        format!(
            "{} initrd=528M,{} dtt.slot=a",
            env["dtt_args"],
            slots::mem_arg(img_a.len() as u64)
        )
    );
    assert!(!env.contains_key("dtt_b_bootargs"), "no slot B yet");
}

/// Kernel arguments as long as the camera's (stock bootargs 489 bytes with `loglevel=3
/// loglevel=0` and the 186-byte stock table; vendor tokens replaced by others of the same
/// length): every U-Boot command stays within its limits and the command line within what the
/// vendor bootm takes. One byte more than that is refused before anything is written.
#[test]
fn camera_length_kernel_arguments_fit_every_u_boot_limit() {
    let key = test_key(1);
    let img_a = image(1, 0x40000);
    let mut cam = Cam::new("arm-long", &key);
    cam.cmdline = String::new();
    cam.put_slot_a(&img_a);
    let mut env = cam.env_vars();
    env.insert("bootargs".into(), CAMERA_LENGTH_BOOTARGS.into());
    cam.env.write_vars(&env).unwrap();
    cam.env.writes = 0;
    assert_eq!(CAMERA_LENGTH_BOOTARGS.len(), 489);
    cam.updater()
        .arm(
            img_a.len() as u64,
            &sha(&img_a),
            Some(ARMED_MTDPARTS),
            "panic=5",
        )
        .unwrap();
    let env = cam.env_vars();
    let a = &env["dtt_a_bootargs"];
    assert_eq!(a.len(), 488, "{a}");
    assert!(a.contains("loglevel=0") && !a.contains("loglevel=3"));
    assert!(a.ends_with("panic=5 initrd=528M,256k dtt.slot=a"), "{a}");
    // The largest slot (0x8C0000, `8960k`) on the camera's arguments: 489 of 496 bytes.
    let max = slots::slot_bootargs(&cam.layout, &env["dtt_args"], Slot::B, 0x8C_0000).unwrap();
    assert_eq!(max.len(), 489, "{max}");
    assert!(max.len() <= slots::BOOTARGS_MAX);
    for k in [
        "bootcmd",
        "dtt_boot_a",
        "dtt_boot_b",
        "dtt_t_a3",
        "dtt_t_b1",
    ] {
        assert!(env[k].len() <= slots::SCRIPT_MAX, "{k}: {}", env[k].len());
    }
    let (booted, hits) = UBoot::power_on_report(&mut cam.env, &|_| true);
    assert!(hits.is_empty(), "{hits:?}");
    assert_eq!(booted.unwrap().bootargs, *a);

    // A vendor token 9 bytes longer: 497 bytes, refused, nothing written.
    let mut cam = Cam::new("arm-too-long", &key);
    cam.put_slot_a(&img_a);
    let mut env = cam.env_vars();
    env.insert(
        "bootargs".into(),
        CAMERA_LENGTH_BOOTARGS.replace("cma=2M", "cma=2M-pad-1234"),
    );
    cam.env.write_vars(&env).unwrap();
    cam.env.writes = 0;
    let e = cam
        .updater()
        .arm(
            img_a.len() as u64,
            &sha(&img_a),
            Some(ARMED_MTDPARTS),
            "panic=5",
        )
        .unwrap_err();
    assert_eq!(e.code, Code::Refused, "{}", e.message);
    assert_eq!(cam.env.writes, 0);
}

/// The old design built bootargs with a `setenv` in the boot command: with the camera's
/// arguments the token expands past 511 bytes and U-Boot cuts it. The simulator must see that.
#[test]
fn the_simulator_catches_a_token_over_u_boot_s_buffer() {
    let key = test_key(1);
    let mut cam = Cam::new("long-token", &key);
    let mut env = cam.env_vars();
    env.insert("dtt_args".into(), "x".repeat(470));
    env.insert(
        "bootcmd".into(),
        "setenv bootargs ${dtt_args} initrd=0x21000000,${dtt_len_a} dtt.slot=a; bootm 0x22000000"
            .into(),
    );
    cam.env.write_vars(&env).unwrap();
    let (_, hits) = UBoot::power_on_report(&mut cam.env, &|_| false);
    assert!(hits.iter().any(|h| h.contains("cut at 511")), "{hits:?}");
}

#[test]
fn slot_update_trial_then_confirm() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let img_b = image(2, 350_000);
    let mut cam = armed_cam("confirm", &key, &img_a);
    let before = cam.protected_snapshot();
    let (m, p) = manifest_for(&key, "1.1.0", 11, 11, &[slot_part(img_b.clone())]);
    let pkg = package(&cam.dir, &key, &m, &p);

    assert_eq!(
        install(&mut cam, &pkg).unwrap(),
        Outcome::RebootRequired(Slot::B)
    );
    assert_eq!(cam.flash.writes, vec!["ROOTFS_B".to_string()]);
    assert_eq!(
        &cam.flash.raw("ROOTFS_B").unwrap()[..img_b.len()],
        &img_b[..]
    );
    assert_eq!(cam.env.writes, 1, "one environment write arms the trial");
    assert_eq!(cam.env_vars()["dtt_try"], "b3");
    // The marker the supervisor starts the on-demand updater by at boot (boot_if_file).
    assert!(
        cam.state.marker().exists(),
        "pending marker written before the trial"
    );
    assert_eq!(
        cam.protected_snapshot(),
        before,
        "boot chain, KEY_CUST, kernels untouched"
    );

    // Power cycle: U-Boot uses one try and boots B.
    let booted = UBoot::power_on(&mut cam.env, &|_| true).unwrap();
    assert_eq!(
        (booted.initrd_source.as_str(), booted.kernel.as_str()),
        (B_SRC, "RECOVERY")
    );
    assert_eq!(cam.env_vars()["dtt_try"], "b2");

    // Linux on B: trial detected, a second install is refused until confirmed.
    cam.cmdline = "dtt.slot=b".into();
    cam.release.counter = 11;
    assert_eq!(
        cam.updater().boot_check().unwrap(),
        BootReport::Trial(Slot::B)
    );
    let (m2, p2) = manifest_for(&key, "1.2.0", 12, 0, &[slot_part(image(3, 1000))]);
    let pkg2 = package(&cam.dir, &key, &m2, &p2);
    assert_eq!(install(&mut cam, &pkg2).unwrap_err().code, Code::Busy);

    assert!(cam.state.marker().exists());
    assert!(cam.updater().confirm().unwrap());
    assert!(
        !cam.state.marker().exists(),
        "confirmed: no updater at the next boot"
    );
    let env = cam.env_vars();
    assert_eq!(env["dtt_slot"], "b");
    assert!(!env.contains_key("dtt_try"));
    assert_eq!(env["dtt_counter"], "11");
    assert_eq!(env["dtt_floor"], "11", "min_counter became the floor");
    // Next power cycles boot B directly, with no environment write.
    let saves_before = cam.env.writes;
    let booted = UBoot::power_on(&mut cam.env, &|_| true).unwrap();
    assert_eq!(booted.initrd_source, B_SRC);
    assert_eq!(cam.env.writes, saves_before);
    assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);
    assert_eq!(cam.protected_snapshot(), before);
}

#[test]
fn hanging_slot_uses_its_tries_then_falls_back() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = armed_cam("hang", &key, &img_a);
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(2, 200_000))]);
    let pkg = package(&cam.dir, &key, &m, &p);
    install(&mut cam, &pkg).unwrap();

    // B "boots" but hangs every time (never confirmed): 3 tries, then A.
    for left in ["b2", "b1"] {
        assert_eq!(
            UBoot::power_on(&mut cam.env, &|_| true)
                .unwrap()
                .initrd_source,
            B_SRC
        );
        assert_eq!(cam.env_vars()["dtt_try"], left);
    }
    assert_eq!(
        UBoot::power_on(&mut cam.env, &|_| true)
            .unwrap()
            .initrd_source,
        B_SRC
    );
    assert!(!cam.env_vars().contains_key("dtt_try"));
    assert_eq!(
        UBoot::power_on(&mut cam.env, &|_| true)
            .unwrap()
            .initrd_source,
        A_SRC
    );

    // Linux on A sees the failed trial.
    cam.cmdline = "dtt.slot=a".into();
    assert_eq!(
        cam.updater().boot_check().unwrap(),
        BootReport::RolledBack {
            failed_slot: Slot::B,
            version: "1.1.0".into()
        }
    );
    let st = cam.updater().counters().unwrap().3;
    assert_eq!(st.last_error.as_deref(), Some("rolled_back"));
    assert!(st.pending.is_none());
    assert!(
        !cam.state.marker().exists(),
        "fallback recorded: marker gone"
    );
    assert_eq!(
        cam.updater().counters().unwrap().0,
        10,
        "counter unchanged by a failed trial"
    );
}

#[test]
fn unbootable_slot_falls_back_in_the_same_power_cycle() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = armed_cam("badimg", &key, &img_a);
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(2, 200_000))]);
    inst(&mut cam, &key, &m, &p).unwrap();
    // bootm refuses the B image: U-Boot goes on to A at once.
    let booted = UBoot::power_on(&mut cam.env, &|src| src != B_SRC).unwrap();
    assert_eq!(booted.initrd_source, A_SRC);
    assert_eq!(cam.env_vars()["dtt_try"], "b2");
    cam.cmdline = "dtt.slot=a".into();
    assert!(matches!(
        cam.updater().boot_check().unwrap(),
        BootReport::RolledBack { .. }
    ));
    assert!(
        !cam.env_vars().contains_key("dtt_try"),
        "leftover tries cleared"
    );
}

/// The updater starts again before the reboot (`--no-reboot`, or camweb asks for the status):
/// U-Boot has used no try yet, so the trial stays armed.
#[test]
fn a_boot_check_before_the_reboot_keeps_the_trial() {
    let key = test_key(1);
    let mut cam = armed_cam("same-boot", &key, &image(1, 300_000));
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(2, 200_000))]);
    inst(&mut cam, &key, &m, &p).unwrap();
    let writes = cam.env.writes;
    for _ in 0..2 {
        assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);
    }
    assert_eq!(cam.env_vars()["dtt_try"], "b3");
    assert_eq!(cam.env.writes, writes);
    let st = cam.state.load().unwrap();
    assert!(st.pending.is_some() && cam.state.marker().exists());
    assert_eq!(st.last_error, None);
    // The reboot then tries B.
    let booted = UBoot::power_on(&mut cam.env, &|_| true).unwrap();
    assert_eq!(booted.initrd_source, B_SRC);
}

/// Power goes after confirm()'s environment write, before state.json: the next boot check
/// finishes the confirm.
#[test]
fn a_confirm_cut_before_the_state_is_finished_at_the_next_boot() {
    let key = test_key(1);
    let mut cam = armed_cam("cut-confirm", &key, &image(1, 300_000));
    let (m, p) = manifest_for(&key, "1.1.0", 12, 11, &[slot_part(image(2, 200_000))]);
    inst(&mut cam, &key, &m, &p).unwrap();
    let installed = cam.state.load().unwrap();
    UBoot::power_on(&mut cam.env, &|_| true).unwrap();
    cam.cmdline = "dtt.slot=b".into();
    cam.release.version = "1.1.0".into();
    cam.release.counter = 12;
    assert!(cam.updater().confirm().unwrap());
    let confirmed = cam.state.load().unwrap();
    cam.state.save(&installed).unwrap(); // what the cut leaves
    let writes = cam.env.writes;

    // An image with another counter in that slot is not the one that was pending.
    cam.release.counter = 10;
    assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);
    assert_eq!(cam.state.load().unwrap(), installed);
    cam.release.counter = 12;

    assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);
    let st = cam.state.load().unwrap();
    assert_eq!(st, confirmed);
    assert_eq!(
        (st.version.as_str(), st.counter, st.floor),
        ("1.1.0", 12, 11)
    );
    assert!(st.pending.is_none() && !cam.state.marker().exists());
    assert_eq!(
        cam.env.writes, writes,
        "the environment was written already"
    );
}

#[test]
fn anti_rollback() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = armed_cam("rollback", &key, &img_a);
    // Running release counter is 10.
    for c in [9, 10] {
        let (m, p) = manifest_for(
            &key,
            "0.9.0",
            c,
            0,
            &[service_part("camweb", image(5, 1000))],
        );
        assert_eq!(
            inst(&mut cam, &key, &m, &p).unwrap_err().code,
            Code::Rollback,
            "{c}"
        );
    }
    // Service update to 12 with min_counter 12 raises the floor.
    let (m, p) = manifest_for(
        &key,
        "1.2.0",
        12,
        12,
        &[service_part("camweb", image(5, 1000))],
    );
    inst(&mut cam, &key, &m, &p).unwrap();
    let (cur, floor, _, _) = cam.updater().counters().unwrap();
    assert_eq!((cur, floor), (12, 12));
    let (m, p) = manifest_for(
        &key,
        "1.1.5",
        11,
        0,
        &[service_part("camweb", image(6, 1000))],
    );
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::Rollback
    );

    // /data wiped: the environment still remembers (dtt_counter / dtt_floor).
    let mut env = cam.env_vars();
    env.insert("dtt_counter".into(), "20".into());
    env.insert("dtt_floor".into(), "18".into());
    cam.env.write_vars(&env).unwrap();
    std::fs::remove_file(&cam.state.path).unwrap();
    let (m, p) = manifest_for(
        &key,
        "1.3.0",
        19,
        0,
        &[service_part("camweb", image(7, 1000))],
    );
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::Rollback
    );
    let (m, p) = manifest_for(
        &key,
        "1.4.0",
        21,
        0,
        &[service_part("camweb", image(7, 1000))],
    );
    assert!(inst(&mut cam, &key, &m, &p).is_ok());
}

#[test]
fn product_and_hardware_checks() {
    let key = test_key(1);
    let mut cam = armed_cam("product", &key, &image(1, 1000));
    let (mut m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(5, 1000))],
    );
    m.product = "dtt-os-m3".into();
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::WrongProduct
    );
    let (mut m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(5, 1000))],
    );
    m.hardware = vec!["A800".into()];
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::WrongProduct
    );
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("recorderd", image(5, 1000))],
    );
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::BadManifest
    );
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(5, 0xC0001))]);
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::NoSpace
    );
    assert!(cam.flash.writes.is_empty());
}

#[test]
fn slot_install_needs_our_boot_script() {
    let key = test_key(1);
    let mut cam = Cam::new("notarmed", &key);
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(2, 1000))]);
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::NotArmed
    );
    assert!(cam.flash.writes.is_empty());
    assert_eq!(cam.env.writes, 0);
}

#[test]
fn service_scope_restart_and_rollback_on_crash() {
    let key = test_key(1);
    let mut cam = armed_cam("service", &key, &image(1, 1000));
    let v1 = image(10, 40_000);
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[service_part("camweb", v1.clone())]);
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap(),
        Outcome::Restarted(vec!["camweb".into()])
    );
    let bin = cam.dir.join("pkg/a/bin/camweb");
    assert_eq!(std::fs::read(&bin).unwrap(), v1);
    assert_eq!(cam.services.restarts, vec!["camweb".to_string()]);
    assert_eq!(
        cam.env.writes, 0,
        "service updates never touch the environment"
    );
    assert!(cam.flash.writes.is_empty());

    // v2 crashes: v1 comes back and is restarted again.
    cam.services.crashing = vec!["camweb".into()];
    let (m, p) = manifest_for(
        &key,
        "1.2.0",
        12,
        0,
        &[service_part("camweb", image(11, 40_000))],
    );
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::Unhealthy
    );
    assert_eq!(std::fs::read(&bin).unwrap(), v1);
    assert_eq!(cam.services.restarts.len(), 3);
    assert_eq!(
        cam.updater().counters().unwrap().0,
        11,
        "counter not raised by a failed update"
    );

    // A first override that crashes is removed (the image's own binary runs again).
    let mut cam = armed_cam("service2", &key, &image(1, 1000));
    cam.services.crashing = vec!["netd".into()];
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("netd", image(12, 1000))],
    );
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::Unhealthy
    );
    assert!(!cam.dir.join("pkg/a/bin/netd").exists());
}

/// An add-on goes with exactly the release that runs, on a camera that is not armed too, and
/// leaves the counters alone; it can be put in again, removed, and one that crashes is gone.
#[test]
fn an_addon_belongs_to_the_running_release() {
    let key = test_key(1);
    // As an SD install with the stock boot set-up leaves it: not armed.
    let mut cam = Cam::new("addon", &key);
    let bin = cam.dir.join("pkg/a/bin/navd");
    let part = || service_part("navd", image(30, 40_000));
    for (version, counter) in [("0.9.0", 9), ("1.1.0", 11), ("1.0.1", 10)] {
        let (m, p) = manifest_for(&key, version, counter, 0, &[part()]);
        assert_eq!(
            inst(&mut cam, &key, &m, &p).unwrap_err().code,
            Code::WrongRelease,
            "{version}"
        );
    }
    // Not beside a component of the firmware, and not under a name nobody knows.
    let camweb = || service_part("camweb", image(31, 1000));
    for parts in [
        vec![part(), camweb()],
        vec![service_part("other", image(32, 100))],
    ] {
        let (m, p) = manifest_for(&key, "1.0.0", 10, 0, &parts);
        let e = inst(&mut cam, &key, &m, &p).unwrap_err();
        assert!(matches!(e.code, Code::BadManifest | Code::Rollback), "{e}");
    }
    assert!(!bin.exists());
    assert!(cam.updater().addons().unwrap().is_empty());

    let (m, p) = manifest_for(&key, "1.0.0", 10, 10, &[part()]);
    for _ in 0..2 {
        assert_eq!(
            inst(&mut cam, &key, &m, &p).unwrap(),
            Outcome::Restarted(vec!["navd".into()])
        );
    }
    assert_eq!(std::fs::read(&bin).unwrap(), image(30, 40_000));
    let (counter, floor, _, st) = cam.updater().counters().unwrap();
    assert_eq!((counter, floor, st.version.as_str()), (10, 0, ""));
    assert_eq!(
        cam.updater().addons().unwrap(),
        [("navd".to_string(), "1.0.0".to_string())]
    );

    cam.updater().remove_addon("navd").unwrap();
    cam.updater().remove_addon("navd").unwrap();
    assert!(!bin.exists() && cam.updater().addons().unwrap().is_empty());
    assert_eq!(cam.services.stops, ["navd", "navd"]);
    assert!(cam.updater().remove_addon("camweb").is_err());
    assert!(cam.updater().remove_addon("../a").is_err());

    // One that does not stay up: nothing of it is left, and nothing is started again.
    cam.services.crashing = vec!["navd".into()];
    let started = cam.services.restarts.len();
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::Unhealthy
    );
    assert!(!bin.exists());
    assert_eq!(cam.services.restarts.len(), started + 1);
    assert_eq!(cam.services.stops.len(), 3);
}

#[test]
fn slot_delta_from_the_running_image() {
    let key = test_key(1);
    let img_a = image(1, 400_000);
    let mut cam = armed_cam("delta", &key, &img_a);
    let mut img_b = img_a.clone();
    img_b[1000..1100].copy_from_slice(&[7u8; 100]);
    img_b.extend_from_slice(&image(9, 20_000));
    let mut part = slot_part(img_b.clone());
    part.base = Some(img_a.clone());
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[part]);
    assert!(p[0].len() < 40_000, "delta is small: {} bytes", p[0].len());
    inst(&mut cam, &key, &m, &p).unwrap();
    assert_eq!(
        &cam.flash.raw("ROOTFS_B").unwrap()[..img_b.len()],
        &img_b[..]
    );

    // A delta against something else is refused before any write.
    let mut cam = armed_cam("delta2", &key, &img_a);
    let mut part = slot_part(img_b.clone());
    part.base = Some(image(77, 400_000));
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[part]);
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap_err().code,
        Code::DeltaBase
    );
    assert!(cam.flash.writes.is_empty());
}

#[test]
fn service_delta_from_the_builtin_binary() {
    let key = test_key(1);
    let mut cam = armed_cam("sdelta", &key, &image(1, 1000));
    let old = image(20, 200_000);
    std::fs::write(cam.dir.join("bin/camweb"), &old).unwrap();
    let mut new = old.clone();
    new[5000] ^= 0xff;
    let mut part = service_part("camweb", new.clone());
    part.base = Some(old);
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[part]);
    inst(&mut cam, &key, &m, &p).unwrap();
    assert_eq!(
        std::fs::read(cam.dir.join("pkg/a/bin/camweb")).unwrap(),
        new
    );
}

#[test]
fn bad_blocks_are_skipped_like_uboot_does() {
    let key = test_key(1);
    let img_a = image(1, 1000);
    let mut cam = armed_cam("badblk", &key, &img_a);
    let mut parts = predicted_partitions();
    parts
        .iter_mut()
        .find(|p| p.name == "ROOTFS_B")
        .unwrap()
        .bad_blocks = vec![0, 2];
    // Rebuild the flash with bad blocks in slot B, keeping slot A's content.
    cam.flash = dtt_updater::flash::FileFlash::create(&cam.dir.join("flash3"), parts).unwrap();
    let i = predicted_partitions()
        .iter()
        .position(|p| p.name == "rootfs")
        .unwrap();
    let mut raw = std::fs::read(cam.dir.join("flash3").join(format!("{i}.img"))).unwrap();
    raw[..img_a.len()].copy_from_slice(&img_a);
    std::fs::write(cam.dir.join("flash3").join(format!("{i}.img")), raw).unwrap();
    let img_b = image(2, 3 * ERASE as usize + 10);
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(img_b.clone())]);
    inst(&mut cam, &key, &m, &p).unwrap();
    let raw = cam.flash.raw("ROOTFS_B").unwrap();
    let e = ERASE as usize;
    assert_eq!(
        &raw[e..2 * e],
        &img_b[..e],
        "block 0 bad: data starts in block 1"
    );
    assert_eq!(&raw[3 * e..4 * e], &img_b[e..2 * e], "block 2 bad: skipped");
}

// ---------------------------------------------------------------------------
// SD install over an armed camera (tools/fwpack `bootenv`, README "U-Boot environment")

/// What the SD script leaves: slot A rewritten, PackTime changed, the boot slots reset to A
/// (what `arm` writes for the new length; tools/emu checks that against the real script).
fn sd_install(cam: &mut Cam, img_a: &[u8], packtime: &str) {
    cam.put_slot_a(img_a);
    let mut env = cam.env_vars();
    for (k, v) in slots::arm_changes(
        &cam.layout,
        &env,
        img_a.len() as u64,
        None,
        "panic=5 console=ttyS0,115200",
    )
    .unwrap()
    {
        if k == "dtt_stock_bootcmd" {
            continue;
        }
        match v {
            Some(v) => env.insert(k, v),
            None => env.remove(&k),
        };
    }
    env.insert("PackTime".into(), packtime.into());
    cam.env.write_vars(&env).unwrap();
    cam.env.writes = 0;
    cam.cmdline = "dtt.slot=a".into();
}

#[test]
fn sd_install_drops_the_pending_install_and_slot_a_overrides() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = armed_cam("sd-reset", &key, &img_a);
    // A service override for slot A, then a slot install of B waiting for its trial.
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        11,
        &[service_part("camweb", image(5, 1000))],
    );
    inst(&mut cam, &key, &m, &p).unwrap();
    let ovr = cam.layout.pkg.dir.join("a/bin/camweb");
    assert!(ovr.exists());
    let (m, p) = manifest_for(&key, "1.2.0", 12, 12, &[slot_part(image(2, 350_000))]);
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap(),
        Outcome::RebootRequired(Slot::B)
    );
    let st = cam.state.load().unwrap();
    assert!(st.pending.is_some() && cam.state.marker().exists());
    assert_eq!(
        st.packtime, "20260204112820",
        "the install records the PackTime it belongs to"
    );

    // The owner SD-installs a new slot A before the trial ran.
    let new_a = image(3, 280_000);
    sd_install(&mut cam, &new_a, "20261220090000");
    assert_eq!(
        cam.updater().boot_check().unwrap(),
        BootReport::SdInstall { armed: true }
    );
    let st = cam.state.load().unwrap();
    assert_eq!(st.pending, None);
    assert!(
        !cam.state.marker().exists(),
        "the updater no longer starts at every boot"
    );
    assert_eq!(
        st.version, "",
        "status reports the running image's release.json again"
    );
    assert!(
        st.services.is_empty() && !ovr.exists(),
        "slot A's overrides were for the old image"
    );
    assert_eq!(
        (st.counter, st.floor),
        (11, 11),
        "anti-rollback does not go back"
    );
    assert_eq!(st.packtime, "20261220090000");
    assert_eq!(
        cam.env.writes, 0,
        "nothing to write: the SD script reset the environment"
    );
    // Once seen, a normal boot; and slot packages install again (into B).
    assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);
    let (m, p) = manifest_for(&key, "1.3.0", 13, 13, &[slot_part(image(4, 300_000))]);
    assert_eq!(
        inst(&mut cam, &key, &m, &p).unwrap(),
        Outcome::RebootRequired(Slot::B)
    );
    // U-Boot boots the trial of B, not the stale state.
    let booted = UBoot::power_on(&mut cam.env, &|_| true).unwrap();
    assert!(booted.bootargs.contains("dtt.slot=b"));
}

/// Overrides the updater cannot remove (a file in place of the directory stands in for a
/// root-owned /pkg, which a test run as root could clear): a slot install stops before the
/// erase, but an SD install seen at boot is still recorded.
#[test]
fn overrides_that_cannot_be_cleared_stop_an_install_before_the_erase() {
    let key = test_key(1);
    let mut cam = armed_cam("pkg-stuck", &key, &image(1, 300_000));
    for s in ["a", "b"] {
        std::fs::create_dir_all(cam.dir.join("pkg").join(s)).unwrap();
        std::fs::write(cam.dir.join("pkg").join(s).join("bin"), "x").unwrap();
    }
    // Records the PackTime first, so the next one counts as an SD install.
    cam.updater().boot_check().unwrap();
    let (m, p) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(2, 200_000))]);
    let e = inst(&mut cam, &key, &m, &p).unwrap_err();
    assert_eq!(e.code, Code::Io, "{}", e.message);
    assert!(e.message.contains("pkg/b/bin"), "{}", e.message);
    assert!(cam.flash.writes.is_empty(), "nothing erased");
    assert_eq!(cam.env.writes, 0);
    assert!(cam.state.load().unwrap().pending.is_none());

    sd_install(&mut cam, &image(3, 280_000), "20261220090000");
    assert_eq!(
        cam.updater().boot_check().unwrap(),
        BootReport::SdInstall { armed: true }
    );
    assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);

    // The image gives /pkg to the updater, which is not root.
    let rcs = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/etc/init.d/rcS"
    );
    let rcs = std::fs::read_to_string(rcs).unwrap();
    let own = rcs.find("chown -Rh updater:updater /pkg").unwrap();
    assert!(own > rcs.find("mount -o bind /run/dtt-vol/pkg /pkg").unwrap());
}

/// A state written before `packtime` existed is only stamped, never reset.
#[test]
fn first_boot_check_only_records_packtime() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = armed_cam("sd-first", &key, &img_a);
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        11,
        &[service_part("camweb", image(5, 1000))],
    );
    inst(&mut cam, &key, &m, &p).unwrap();
    let mut st = cam.state.load().unwrap();
    st.packtime.clear();
    cam.state.save(&st).unwrap();
    assert_eq!(cam.updater().boot_check().unwrap(), BootReport::Normal);
    let st = cam.state.load().unwrap();
    assert_eq!((st.version.as_str(), st.services.len()), ("1.1.0", 1));
    assert_eq!(st.packtime, "20260204112820");
}

/// An SD install arms the camera; `arm` then finds everything in place and writes nothing,
/// or writes only what differs. It refuses to run off slot A or during a trial.
#[test]
fn arm_on_an_armed_camera_checks_and_writes_only_differences() {
    let key = test_key(1);
    let img_a = image(1, 300_000);
    let mut cam = armed_cam("arm-again", &key, &img_a);
    let new_a = image(3, 280_000);
    sd_install(&mut cam, &new_a, "20261220090000");
    let arm = |cam: &mut Cam, img: &[u8]| {
        cam.updater().arm(
            img.len() as u64,
            &sha(img),
            None,
            "panic=5 console=ttyS0,115200",
        )
    };
    assert_eq!(arm(&mut cam, &new_a).unwrap(), Vec::<String>::new());
    assert_eq!(cam.env.writes, 0);
    // The old image's hash: slot A does not hold it.
    assert_eq!(arm(&mut cam, &img_a).unwrap_err().code, Code::BadHash);
    // A dtt_args the SD script made from another bootargs: arm makes it the camera's.
    let mut env = cam.env_vars();
    let want = env["dtt_args"].clone();
    env.insert("dtt_args".into(), "mtdparts=x panic=5".into());
    cam.env.write_vars(&env).unwrap();
    cam.env.writes = 0;
    assert_eq!(arm(&mut cam, &new_a).unwrap(), vec!["dtt_args".to_string()]);
    assert_eq!(
        (cam.env.writes, cam.env_vars()["dtt_args"].clone()),
        (1, want)
    );
    // The media heap an SD image made smaller (fwpack `--mma-heap`) is only in `dtt_args`:
    // arm keeps it, and gives slot A's command line the same.
    let mut env = cam.env_vars();
    let small = |v: &str| v.replace("sz=0x17E9C000", "sz=0x10000000");
    for k in ["dtt_args", "dtt_a_bootargs"] {
        let v = small(&env[k]);
        assert_ne!(v, env[k], "{k}");
        env.insert(k.into(), v);
    }
    cam.env.write_vars(&env).unwrap();
    cam.env.writes = 0;
    assert_eq!(arm(&mut cam, &new_a).unwrap(), Vec::<String>::new());
    assert_eq!((cam.env.writes, cam.env_vars()), (0, env));
    // A trial pending, or running slot B: refused, nothing written.
    let mut env = cam.env_vars();
    env.insert("dtt_try".into(), "b3".into());
    cam.env.write_vars(&env).unwrap();
    cam.env.writes = 0;
    assert_eq!(arm(&mut cam, &new_a).unwrap_err().code, Code::Busy);
    cam.cmdline = "dtt.slot=b".into();
    assert_eq!(arm(&mut cam, &new_a).unwrap_err().code, Code::NotArmed);
    assert_eq!(cam.env.writes, 0);
}

/// The image's layout accepts packages from the tmpfs rcS makes for camweb (the card is
/// root's), and it is big enough for the largest slot image plus the 1 MiB camweb keeps free.
#[test]
fn packages_are_staged_in_a_tmpfs_of_their_own() {
    let os = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/etc"
    );
    let text = std::fs::read_to_string(format!("{os}/dtt/layout.toml")).unwrap();
    let l = dtt_updater::layout::Layout::parse(&text).unwrap();
    for d in ["/run/dtt-update", "/data/update", "/mnt/mmc/.dtt-update"] {
        assert!(l.paths.staging.iter().any(|p| p.as_os_str() == d), "{d}");
    }
    let rcs = std::fs::read_to_string(format!("{os}/init.d/rcS")).unwrap();
    let mount = rcs
        .lines()
        .find(|l| l.contains("mount -t tmpfs") && l.contains(" /run/dtt-update"))
        .expect("tmpfs for packages");
    assert!(
        mount.contains("mode=2750,nosuid,nodev,noexec,size=12m"),
        "{mount}"
    );
    assert!(l.slot.a.max_bytes.max(l.slot.b.max_bytes) + (1 << 20) <= 12 << 20);
    assert!(rcs.contains("chown camweb:dtt-update /run/dtt-update"));
}
