//! The owner's start picture (API.md §10.7): `GET`/`PUT`/`DELETE /api/v1/start-picture`
//! through dtt-core's client, against camweb in mock mode with the stock recorder's features.

mod common;

use std::os::unix::fs::MetadataExt as _;

use common::{Opts, request, test_server, test_server_opts};
use dtt_core::client::{CameraAction, ClientError};

/// The contract's test picture (CONTRACTS "Start picture").
fn picture() -> Vec<u8> {
    let px = |x: usize, y: usize| [(x / 56) as u8, (y / 32) as u8, ((x + y) % 16) as u8];
    let mut b = b"DTTPIC01".to_vec();
    b.extend(896u16.to_le_bytes());
    b.extend(512u16.to_le_bytes());
    b.extend(0x085a_965d_u32.to_le_bytes());
    b.extend([0; 4]);
    for y in 0..512 {
        for x in (0..896).step_by(2) {
            let ([r0, g0, b0], [r1, g1, b1]) = (px(x, y), px(x + 1, y));
            b.extend([r0 << 4 | g0, b0 << 4 | r1, g1 << 4 | b1]);
        }
    }
    b
}

#[test]
fn set_refuse_and_remove() {
    let ts = test_server_opts(Opts {
        phase1: true,
        ..Opts::default()
    });
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let none = c.start_picture().expect("none");
    assert_eq!(
        (none.id.as_deref(), none.width, none.height, none.bytes),
        (None, 896, 512, 688_148)
    );

    let good = picture();
    let set = c.start_picture_set(&good).expect("set");
    assert_eq!(set.id.as_deref(), Some("085a965d"));
    let file = ts.dir.path().join("data").join("start-picture.bin");
    assert_eq!(std::fs::read(&file).unwrap(), good);
    let first = std::fs::metadata(&file).unwrap();
    assert_eq!(first.mode() & 0o777, 0o600);

    // Again: nothing is written to the flash.
    assert_eq!(c.start_picture_set(&good).expect("again"), set);
    assert_eq!(std::fs::metadata(&file).unwrap().ino(), first.ino());

    // Refused ones leave the picture that is there.
    let mut damaged = good.clone();
    damaged[600_000] ^= 1;
    for (bad, want) in [
        (damaged, "bad_picture"),
        (good[..1000].to_vec(), "bad_picture"),
        ([good.as_slice(), &[0]].concat(), "too_large"),
    ] {
        match c.start_picture_set(&bad).expect_err("refused") {
            ClientError::Api { code, .. } => assert_eq!(code, want),
            e => panic!("{e:?}"),
        }
    }
    assert_eq!(c.start_picture().expect("still"), set);

    assert_eq!(c.start_picture_reset().expect("reset"), none);
    assert!(!file.exists());
    assert_eq!(c.start_picture_reset().expect("reset twice"), none);
}

#[test]
fn only_paired_devices_and_not_after_a_factory_reset() {
    let ts = test_server();
    let path = "/api/v1/start-picture";
    let csrf = [("X-Camweb", "1")];
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(b"DTTPIC01".to_vec())),
        ("DELETE", None),
    ] {
        let r = request(ts.addr, method, path, &csrf, body.as_deref());
        assert_eq!(r.status, 401, "{method}");
    }
    let phone = ts.pair("Pixel");
    phone.client.start_picture_set(&picture()).expect("set");
    phone
        .client
        .action(CameraAction::FactoryReset, true)
        .expect("factory reset");
    let again = ts.pair("Pixel again");
    assert_eq!(again.client.start_picture().expect("status").id, None);
}
