//! NAND write protection around the updater's own writes (src/protect.rs). The
//! control device is a plain file here: we check what was written to it and when.

mod common;

use std::path::Path;

use dtt_updater::env::{BootEnv, FwEnvTool};
use dtt_updater::protect::{NandProtect, OFF, ON};
use dtt_updater::{Code, UpdateError};

fn protect(dir: &Path) -> NandProtect {
    let device = dir.join("apk_nand_protect");
    std::fs::write(&device, ON).unwrap(); // as bringup.sh leaves it
    NandProtect { device }
}

fn state(p: &NandProtect) -> String {
    std::fs::read_to_string(&p.device).unwrap()
}

#[test]
fn lowered_during_the_write_and_raised_after() {
    let d = common::tempdir("protect1");
    let p = protect(d.as_path());
    let seen = p.unlocked(|| Ok(state(&p))).unwrap();
    assert_eq!(seen, OFF);
    assert_eq!(state(&p), ON);
}

#[test]
fn raised_again_when_the_write_fails() {
    let d = common::tempdir("protect2");
    let p = protect(d.as_path());
    let r: Result<(), _> = p.unlocked(|| Err(UpdateError::new(Code::Io, "erase failed")));
    assert_eq!(r.unwrap_err().code, Code::Io);
    assert_eq!(state(&p), ON);
}

#[test]
fn raised_again_when_the_write_panics() {
    let d = common::tempdir("protect3");
    let p = protect(d.as_path());
    let r = std::panic::catch_unwind(|| {
        p.unlocked(|| -> dtt_updater::error::Result<()> { panic!("boom") })
    });
    assert!(r.is_err());
    assert_eq!(state(&p), ON);
}

#[test]
fn no_driver_means_write_unchanged_and_nothing_created() {
    let d = common::tempdir("protect4");
    let p = NandProtect {
        device: d.as_path().join("apk_nand_protect"),
    };
    assert_eq!(p.unlocked(|| Ok(7)).unwrap(), 7);
    assert!(!p.device.exists());
}

#[test]
fn write_not_attempted_if_protection_cannot_be_lowered() {
    let d = common::tempdir("protect5");
    // A directory cannot be opened for writing: stands in for a driver that refuses.
    let p = NandProtect {
        device: d.as_path().to_path_buf(),
    };
    let mut ran = false;
    let r = p.unlocked(|| {
        ran = true;
        Ok(())
    });
    assert!(r.is_err());
    assert!(!ran);
}

/// `fw_setenv` (a stub here) runs while protection is lowered.
#[cfg(unix)]
#[test]
fn fw_setenv_runs_unlocked() {
    use std::os::unix::fs::PermissionsExt;
    let d = common::tempdir("protect6");
    let p = protect(d.as_path());
    // sysfs: mtd5 is ENV0; fw_env.config points at it.
    let sysfs = d.as_path().join("sys");
    std::fs::create_dir_all(sysfs.join("mtd5")).unwrap();
    std::fs::write(sysfs.join("mtd5/name"), "ENV0\n").unwrap();
    std::fs::write(sysfs.join("mtd5/size"), "262144\n").unwrap();
    std::fs::write(sysfs.join("mtd5/offset"), "3670016\n").unwrap();
    let config = d.as_path().join("fw_env.config");
    std::fs::write(&config, "/dev/mtd5 0x0 0x10000 0x20000\n").unwrap();
    let seen = d.as_path().join("seen");
    let setenv = d.as_path().join("fw_setenv");
    std::fs::write(
        &setenv,
        format!(
            "#!/bin/sh\ncat '{}' > '{}'\n",
            p.device.display(),
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&setenv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut env = FwEnvTool {
        printenv: "/nonexistent".into(),
        setenv,
        config,
        sysfs,
        env_partition: "ENV0".into(),
        scratch: d.as_path().join("run"),
        protect: p.clone(),
    };
    env.apply(&[("dtt_slot".to_string(), Some("b".to_string()))])
        .unwrap();
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), OFF);
    assert_eq!(state(&p), ON);
}

/// A stop of the updater (SIGTERM to its process group, as the supervisor sends it) does not
/// reach fw_setenv, which may be between the erase and the write of the environment.
#[cfg(unix)]
#[test]
fn fw_setenv_runs_in_a_process_group_of_its_own() {
    use std::os::unix::fs::PermissionsExt;
    let d = common::tempdir("protect8");
    let sysfs = d.as_path().join("sys");
    std::fs::create_dir_all(sysfs.join("mtd5")).unwrap();
    std::fs::write(sysfs.join("mtd5/name"), "ENV0\n").unwrap();
    std::fs::write(sysfs.join("mtd5/size"), "262144\n").unwrap();
    let config = d.as_path().join("fw_env.config");
    std::fs::write(&config, "/dev/mtd5 0x0 0x20000 0x40000\n").unwrap();
    let seen = d.as_path().join("seen");
    let setenv = d.as_path().join("fw_setenv");
    std::fs::write(
        &setenv,
        format!(
            "#!/bin/sh\necho $$ $(ps -o pgid= -p $$) > '{}'\n",
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&setenv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut env = FwEnvTool {
        printenv: "/nonexistent".into(),
        setenv,
        config,
        sysfs,
        env_partition: "ENV0".into(),
        scratch: d.as_path().join("run"),
        protect: protect(d.as_path()),
    };
    env.apply(&[("dtt_slot".to_string(), Some("b".to_string()))])
        .unwrap();
    let seen = std::fs::read_to_string(&seen).unwrap();
    let (pid, pgid) = seen.trim().split_once(' ').unwrap();
    assert_eq!(pid, pgid, "leader of its own group");
}

/// fw_printenv runs with its lock in the updater's own directory (`-l`), and the
/// environment tool refuses a config that points at anything but ENV0.
#[cfg(unix)]
#[test]
fn env_tool_locks_in_its_own_dir_and_checks_env0() {
    use std::os::unix::fs::PermissionsExt;
    let d = common::tempdir("protect7");
    let sysfs = d.as_path().join("sys");
    std::fs::create_dir_all(sysfs.join("mtd5")).unwrap();
    std::fs::write(sysfs.join("mtd5/name"), "ENV0\n").unwrap();
    std::fs::write(sysfs.join("mtd5/size"), "262144\n").unwrap();
    std::fs::write(sysfs.join("mtd5/offset"), "3670016\n").unwrap();
    let config = d.as_path().join("fw_env.config");
    std::fs::write(&config, "/dev/mtd5 0x0 0x20000 0x40000\n").unwrap();
    let args = d.as_path().join("args");
    let printenv = d.as_path().join("fw_printenv");
    std::fs::write(
        &printenv,
        format!(
            "#!/bin/sh\necho \"$@\" > '{}'\necho dtt_slot=a\n",
            args.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&printenv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = d.as_path().join("run/updater");
    let mut env = FwEnvTool {
        printenv,
        setenv: "/nonexistent".into(),
        config: config.clone(),
        sysfs: sysfs.clone(),
        env_partition: "ENV0".into(),
        scratch: run.clone(),
        protect: protect(d.as_path()),
    };
    let vars = env.load().unwrap();
    assert_eq!(vars.get("dtt_slot").map(String::as_str), Some("a"));
    let a = std::fs::read_to_string(&args).unwrap();
    assert!(a.starts_with(&format!("-l {} -c ", run.display())), "{a}");
    assert!(run.join("fw_printenv.lock").is_file());
    env.check_config().unwrap();

    // The old predicted name, or ENV0 somewhere else, is refused.
    std::fs::write(sysfs.join("mtd5/name"), "ENV\n").unwrap();
    assert_eq!(env.check_config().unwrap_err().code, Code::Refused);
    std::fs::write(sysfs.join("mtd5/name"), "ENV0\n").unwrap();
    std::fs::write(sysfs.join("mtd5/offset"), "3932160\n").unwrap();
    assert_eq!(env.check_config().unwrap_err().code, Code::Refused);
}
