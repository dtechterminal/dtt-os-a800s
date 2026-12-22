//! The bench subcommands belong to the feature `lab`: with it (the default) the binary has
//! them, without it (the recorderd of an image without lab access) they are unknown words and
//! print the usage. What an image needs is there either way.

use std::process::{Command, Output};

fn recorderd(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_recorderd"))
        .args(args)
        .output()
        .unwrap()
}

/// `sim`, `live-probe` and `ab-crops` need no camera backend, so every build can ask. Given
/// arguments that end them at once, they fail with their own error (1); unknown, they are a
/// usage error (2).
#[test]
fn the_bench_subcommands_come_with_the_lab_feature() {
    let want = if cfg!(feature = "lab") { 1 } else { 2 };
    for args in [
        &["sim"][..],
        &["live-probe", "--socket", "/nonexistent/recorderd.sock"],
        &["ab-crops", "--in", "/nonexistent"],
    ] {
        let o = recorderd(args);
        assert_eq!(o.status.code(), Some(want), "{args:?}: {o:?}");
    }
    let usage = String::from_utf8(recorderd(&[]).stderr).unwrap();
    for name in ["live-probe", "hw-test", "ab-test"] {
        assert_eq!(usage.contains(name), cfg!(feature = "lab"), "{usage}");
    }
}

/// `recover`, `verify-log` and `call` are in every build.
#[test]
fn the_other_subcommands_are_always_there() {
    let o = recorderd(&["call", "--socket", "/nonexistent/recorderd.sock", "{}"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let o = recorderd(&["verify-log", "--data", "/nonexistent"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let usage = String::from_utf8(recorderd(&[]).stderr).unwrap();
    for name in ["recover", "verify-log", "call"] {
        assert!(usage.contains(name), "{usage}");
    }
}
