//! The built `dtt` binary run the way the image runs it: through a link named after the applet
//! (the supervisor's `exec` path, e.g. the on-demand `/usr/bin/dtt-updater serve` camweb asks
//! for with `start:updater`), and as `dtt APPLET`.

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const DTT: &str = env!("CARGO_BIN_EXE_dtt");

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn links() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dtt-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["dtt-updater", "perfd", "camweb", "speedcamd"] {
        symlink(DTT, dir.join(name)).unwrap();
    }
    dir
}

fn run(path: &Path, args: &[&str]) -> Output {
    Command::new(path).args(args).output().unwrap()
}

#[test]
fn a_link_runs_its_applet() {
    let dir = links();
    let o = run(&dir.join("dtt-updater"), &[]);
    assert!(text(&o).contains("usage: dtt-updater "), "{}", text(&o));
    let o = run(&dir.join("perfd"), &[]);
    assert!(text(&o).contains("usage: perfd "), "{}", text(&o));
    let o = run(&dir.join("speedcamd"), &[]);
    assert!(text(&o).contains("usage: speedcamd "), "{}", text(&o));
    let o = run(&dir.join("camweb"), &["rearfix", "--help"]);
    assert!(text(&o).contains("usage: camweb rearfix"), "{}", text(&o));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn dtt_applet_runs_the_applet() {
    let o = run(Path::new(DTT), &["dtt-updater"]);
    assert!(text(&o).contains("usage: dtt-updater "), "{}", text(&o));
}

#[test]
fn unknown_names_get_the_applet_list() {
    let o = run(Path::new(DTT), &["recorderd"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("applets: camweb "), "{}", text(&o));
    let o = run(Path::new(DTT), &["--list"]);
    assert!(o.status.success());
    assert!(text(&o).contains("dtt-updater"), "{}", text(&o));
}
