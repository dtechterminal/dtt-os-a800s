//! The release keyring built into the updater (`keys::Keyring::built_in`).
//!
//! `keys/release-pubkeys.txt` (committed: the public half of the release key) unless
//! `DTT_RELEASE_PUBKEYS` is set at build time, which replaces it (test and lab keys).
//! Every entry must be 64 hex characters; anything else stops the build, so a typo can
//! never produce an updater that silently trusts nothing.

use std::path::Path;

fn main() {
    let file = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("keys")
        .join("release-pubkeys.txt");
    println!("cargo:rerun-if-changed={}", file.display());
    println!("cargo:rerun-if-env-changed=DTT_RELEASE_PUBKEYS");
    let (source, text) = match std::env::var("DTT_RELEASE_PUBKEYS") {
        Ok(v) => ("DTT_RELEASE_PUBKEYS".to_string(), v),
        Err(_) => (
            file.display().to_string(),
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display())),
        ),
    };
    let mut keys = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        for k in line
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            assert!(
                k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()),
                "{source}: release key is not 64 hex characters: {k:?}"
            );
            keys.push(k.to_ascii_lowercase());
        }
    }
    println!(
        "cargo:rustc-env=DTT_BUILTIN_RELEASE_PUBKEYS={}",
        keys.join(",")
    );
}
