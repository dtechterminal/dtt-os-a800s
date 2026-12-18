//! zstd payloads and `--patch-from` deltas through the pure-Rust decoder.
mod common;

use common::*;
use dtt_updater::delta::{DEFAULT_MAX_WINDOW, decode_zstd};
use dtt_updater::error::Code;

/// `tests/fixtures/cli-patch-from.zst` was made by the zstd 1.6.0 CLI:
/// `zstd -19 --patch-from=base new`, with base = image(31, 300000) and
/// new = base with bytes 50000..50100 set to 9, then image(32, 10000) appended.
fn cli_inputs() -> (Vec<u8>, Vec<u8>) {
    let base = image(31, 300_000);
    let mut new = base.clone();
    new[50_000..50_100].copy_from_slice(&[9u8; 100]);
    new.extend_from_slice(&image(32, 10_000));
    (base, new)
}

#[test]
fn decodes_a_delta_made_by_the_zstd_cli() {
    let (base, new) = cli_inputs();
    assert_eq!(
        sha(&new),
        "71008ca39cf83ddd3955a74c0c02f5c16cb3087ba5b8d9f0d7225f2636c817e8"
    );
    let patch = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cli-patch-from.zst"
    ))
    .unwrap();
    let mut out = Vec::new();
    let n = decode_zstd(
        &patch[..],
        Some(base),
        &mut out,
        new.len() as u64,
        DEFAULT_MAX_WINDOW,
    )
    .unwrap();
    assert_eq!(n as usize, new.len());
    assert_eq!(out, new);
}

#[test]
fn delta_against_the_wrong_base_does_not_reproduce_the_content() {
    let (_, new) = cli_inputs();
    let patch = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cli-patch-from.zst"
    ))
    .unwrap();
    let mut out = Vec::new();
    let r = decode_zstd(
        &patch[..],
        Some(image(99, 300_000)),
        &mut out,
        new.len() as u64,
        DEFAULT_MAX_WINDOW,
    );
    assert!(r.is_err() || out != new);
}

#[test]
fn full_payload_round_trip_and_size_limit() {
    let data = image(5, 200_000);
    let z = zstd(&data, None);
    let mut out = Vec::new();
    decode_zstd(
        &z[..],
        None,
        &mut out,
        data.len() as u64,
        DEFAULT_MAX_WINDOW,
    )
    .unwrap();
    assert_eq!(out, data);
    // One byte more than the manifest allows: refused.
    let mut out = Vec::new();
    let e = decode_zstd(
        &z[..],
        None,
        &mut out,
        data.len() as u64 - 1,
        DEFAULT_MAX_WINDOW,
    )
    .unwrap_err();
    assert_eq!(e.code, Code::BadHash);
}

#[test]
fn window_limit_and_frame_rules() {
    let base = image(5, 300_000);
    let mut new = base.clone();
    new.push(1);
    let z = zstd(&new, Some(&base));
    // A window cap below what the frame needs is refused.
    let mut out = Vec::new();
    assert!(
        decode_zstd(
            &z[..],
            Some(base.clone()),
            &mut out,
            new.len() as u64,
            64 * 1024
        )
        .is_err()
    );
    // Two frames are fine for a full payload, not for a delta.
    let a = zstd(b"hello ", None);
    let b = zstd(b"world", None);
    let two = [a.clone(), b].concat();
    let mut out = Vec::new();
    decode_zstd(&two[..], None, &mut out, 100, DEFAULT_MAX_WINDOW).unwrap();
    assert_eq!(out, b"hello world");
    let two = [z.clone(), a].concat();
    let mut out = Vec::new();
    assert!(decode_zstd(&two[..], Some(base), &mut out, 1 << 20, DEFAULT_MAX_WINDOW).is_err());
    // Garbage and empty input.
    let mut out = Vec::new();
    assert!(decode_zstd(&b"not zstd"[..], None, &mut out, 100, DEFAULT_MAX_WINDOW).is_err());
    assert!(decode_zstd(&b""[..], None, &mut out, 100, DEFAULT_MAX_WINDOW).is_err());
}
