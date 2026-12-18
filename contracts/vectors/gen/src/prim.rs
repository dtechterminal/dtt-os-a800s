//! Primitives and small helpers, each pinned to published test vectors by `self_test()`.

use base64::Engine as _;
use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit as _, Payload};
use ed25519_dalek::{Signer as _, SigningKey, Verifier as _, VerifyingKey};
use hmac::{Hmac, Mac as _};
use sha2::{Digest as _, Sha256};

pub fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    m.update(msg);
    m.finalize().into_bytes().into()
}

pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    // RFC 5869: PRK = HMAC-Hash(salt, IKM).
    hmac_sha256(salt, ikm)
}

pub fn hkdf_expand(prk: &[u8], info: &[u8], n: usize) -> Vec<u8> {
    let hk = hkdf::Hkdf::<Sha256>::from_prk(prk).expect("PRK is 32 bytes");
    let mut out = vec![0u8; n];
    hk.expand(info, &mut out).expect("length within 255*32");
    out
}

pub fn aead_seal(key: &[u8; 32], nonce: &[u8; 12], plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
    let c = ChaCha20Poly1305::new_from_slice(key).expect("32-byte key");
    c.encrypt(
        &(*nonce).into(),
        Payload {
            msg: plaintext,
            aad,
        },
    )
    .expect("ChaCha20-Poly1305 seal")
}

pub fn ed25519_public(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

pub fn ed25519_sign(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    SigningKey::from_bytes(seed).sign(msg).to_bytes()
}

pub fn ed25519_verify(public: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(public) else {
        return false;
    };
    vk.verify(msg, &ed25519_dalek::Signature::from_bytes(sig))
        .is_ok()
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex literal"))
        .collect()
}

pub fn b64u(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// Deterministic pseudo-random bytes: SHA-256 in counter mode over a label.
pub fn test_bytes(label: &str, n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n + 32);
    let mut i = 0u32;
    while out.len() < n {
        out.extend_from_slice(&sha256(format!("dtt-vector:{label}:{i}").as_bytes()));
        i += 1;
    }
    out.truncate(n);
    out
}

pub fn test_hex(label: &str, n: usize) -> String {
    hex(&test_bytes(label, n))
}

fn leb128(mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

/// Length-value concatenation: each part prefixed with its LEB128 length.
pub fn lv_cat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend(leb128(p.len()));
        out.extend_from_slice(p);
    }
    out
}

/// RFC 3339 UTC with whole seconds, e.g. 2026-12-18T09:00:00Z.
pub fn utc(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Pins every primitive to published vectors, so the generator cannot merely agree with itself.
/// Base45 (RFC 9285), written independently of the core crate's version.
pub fn base45(b: &[u8]) -> String {
    const A: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";
    let mut out = String::new();
    for chunk in b.chunks(2) {
        let (mut n, digits) = match chunk {
            [x, y] => (u32::from(*x) * 256 + u32::from(*y), 3),
            [x] => (u32::from(*x), 2),
            _ => unreachable!(),
        };
        for _ in 0..digits {
            out.push(A[(n % 45) as usize] as char);
            n /= 45;
        }
    }
    out
}

pub fn self_test() {
    // RFC 9285 section 4.3 examples.
    for (plain, enc) in [
        (&b"AB"[..], "BB8"),
        (b"Hello!!", "%69 VD92EX0"),
        (b"base-45", "UJCLQE7W581"),
        (b"ietf!", "QED8WEX0"),
    ] {
        assert_eq!(base45(plain), enc, "Base45");
    }
    // FIPS 180-2 / RFC 6234: SHA-256("abc").
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "SHA-256"
    );
    // RFC 4231 HMAC-SHA256 test cases 1, 2, 3, 4, 6 and 7 (5 is a truncated output).
    let rfc4231: [(Vec<u8>, Vec<u8>, &str); 6] = [
        (
            vec![0x0b; 20],
            b"Hi There".to_vec(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        ),
        (
            b"Jefe".to_vec(),
            b"what do ya want for nothing?".to_vec(),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        ),
        (
            vec![0xaa; 20],
            vec![0xdd; 50],
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
        ),
        (
            (1u8..=25).collect(),
            vec![0xcd; 50],
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
        ),
        (
            vec![0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        ),
        (
            vec![0xaa; 131],
            b"This is a test using a larger than block-size key and a larger than block-size \
              data. The key needs to be hashed before being used by the HMAC algorithm."
                .to_vec(),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
        ),
    ];
    for (i, (key, data, want)) in rfc4231.iter().enumerate() {
        assert_eq!(hex(&hmac_sha256(key, data)), *want, "RFC 4231 case {i}");
    }
    // RFC 5869 A.1.
    let prk = hkdf_extract(&(0u8..13).collect::<Vec<_>>(), &[0x0b; 22]);
    assert_eq!(
        hex(&hkdf_expand(&prk, &(0xf0u8..0xfa).collect::<Vec<_>>(), 42)),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
        "HKDF"
    );
    // RFC 8439 2.8.2.
    let key: [u8; 32] = (0x80u8..0xa0).collect::<Vec<_>>().try_into().unwrap();
    let nonce: [u8; 12] = unhex("070000004041424344454647").try_into().unwrap();
    let sealed = aead_seal(
        &key,
        &nonce,
        b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the \
          future, sunscreen would be it.",
        &unhex("50515253c0c1c2c3c4c5c6c7"),
    );
    assert_eq!(
        hex(&sealed[..16]),
        "d31a8d34648e60db7b86afbc53ef7ec2",
        "AEAD ciphertext"
    );
    assert_eq!(
        hex(&sealed[sealed.len() - 16..]),
        "1ae10b594f09e26a7e902ecbd0600691",
        "AEAD tag"
    );
    // RFC 8032 7.1 TEST 1.
    let sk: [u8; 32] = unhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        .try_into()
        .unwrap();
    let pk = ed25519_public(&sk);
    assert_eq!(
        hex(&pk),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "Ed25519 public key"
    );
    let sig = ed25519_sign(&sk, b"");
    assert_eq!(
        hex(&sig),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bac\
         c61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        "Ed25519 signature"
    );
    assert!(
        ed25519_verify(&pk, b"", &sig) && !ed25519_verify(&pk, b"x", &sig),
        "Ed25519 verify"
    );
    // draft-irtf-cfrg-cpace A.1 examples for LEB128 length-value concatenation.
    assert_eq!(
        hex(&lv_cat(&[b"1234", b"5", b"", b"678"])),
        "043132333401350003363738",
        "lv_cat"
    );
    assert_eq!(leb128(300), [0xac, 0x02], "leb128");
    assert_eq!(utc(1_797_584_400), "2026-12-18T09:00:00Z", "utc");
    assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z", "utc leap day");
}
