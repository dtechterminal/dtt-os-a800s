//! `stopgap/autorun_dtt_net.sh` is sourced by the 350d boot script in one shell: it must
//! never exit, must do nothing unless enabled, and must start netd in the background.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/stopgap/autorun_dtt_net.sh");

fn card(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("netd-autorun-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("sd/dtt-net")).unwrap();
    std::fs::create_dir_all(d.join("tmp")).unwrap();
    // A stand-in netd that records its arguments.
    std::fs::write(
        d.join("sd/dtt-net/netd"),
        format!("#!/bin/sh\necho \"$@\" > {}/args\n", d.display()),
    )
    .unwrap();
    d
}

/// Sources the script like check_for_mmc.sh does, then prints a marker.
fn source(d: &Path) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!(". {SCRIPT}; echo still-here"))
        .env("DTTNET_SD", d.join("sd"))
        .env("DTTNET_TMP", d.join("tmp"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn wait_for(p: &Path) -> Option<String> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        if let Ok(s) = std::fs::read_to_string(p)
            && !s.is_empty()
        {
            return Some(s);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[test]
fn disabled_by_default() {
    let d = card("off");
    assert_eq!(source(&d), "still-here\n");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!d.join("args").exists());
    assert!(!d.join("tmp/dtt-netd").exists(), "nothing copied");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn enabled_runs_netd_from_ram_and_returns() {
    let d = card("on");
    std::fs::write(d.join("sd/dtt-net/ENABLE"), "").unwrap();
    assert_eq!(source(&d), "still-here\n");
    let args = wait_for(&d.join("args")).expect("netd started");
    let sd = d.join("sd");
    assert_eq!(
        args.trim(),
        format!(
            "stopgap --sd {} --log {}/dtt-net/stopgap.log",
            sd.display(),
            sd.display()
        )
    );
    assert!(d.join("tmp/dtt-netd").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn enabled_without_the_binary_does_nothing() {
    let d = card("nobin");
    std::fs::write(d.join("sd/dtt-net/ENABLE"), "").unwrap();
    std::fs::remove_file(d.join("sd/dtt-net/netd")).unwrap();
    assert_eq!(source(&d), "still-here\n");
    assert!(!d.join("tmp/dtt-netd").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn has_no_exit_and_no_shell_options() {
    let text = std::fs::read_to_string(SCRIPT).unwrap();
    for (n, l) in text.lines().enumerate() {
        let code = l.split('#').next().unwrap().trim();
        let words: Vec<&str> = code
            .split(|c: char| c.is_whitespace() || c == ';')
            .collect();
        assert!(!words.contains(&"exit"), "line {}: {l}", n + 1);
        assert!(!words.contains(&"set"), "line {}: {l}", n + 1);
        assert!(!words.contains(&"return"), "line {}: {l}", n + 1);
    }
    // Every variable it assigns is prefixed.
    for l in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        if let Some((name, _)) = l.trim().split_once('=')
            && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            && !name.is_empty()
        {
            assert!(name.starts_with("DTTNET_"), "{l}");
        }
    }
}
