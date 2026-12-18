//! Small encoding helpers shared by every module: lowercase hex, base64url without padding
//! (API.md §2.1), Base45 (RFC 9285, the pairing QR code), SHA-256, LEB128 length-value
//! concatenation (`lv_cat`, API.md §3.3) and OS randomness.

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[usize::from(b >> 4)] as char);
        s.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    s
}

/// Decodes hex in either case. `None` on odd length or a non-hex character.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = s.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    pairs
        .iter()
        .map(|&[hi, lo]| Some((nibble(hi)? << 4) | nibble(lo)?))
        .collect()
}

/// True when `s` is exactly `len` lowercase hex characters (the API's identifier syntax).
pub fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Decodes exactly `N` bytes from lowercase hex; anything else is `None`.
pub fn unhex_lower<const N: usize>(s: &str) -> Option<[u8; N]> {
    if !is_lower_hex(s, N * 2) {
        return None;
    }
    unhex(s)?.try_into().ok()
}

/// base64url without padding.
pub fn b64u(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes base64url without padding. `None` on any error.
pub fn unb64u(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()
}

/// The Base45 alphabet (RFC 9285): exactly the QR code alphanumeric character set.
pub const BASE45_ALPHABET: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

/// Base45 (RFC 9285): every 2 bytes become 3 characters, a last single byte 2 characters.
pub fn base45(bytes: &[u8]) -> String {
    let (pairs, rest) = bytes.as_chunks::<2>();
    let mut s = String::with_capacity(bytes.len().div_ceil(2) * 3);
    let mut push = |mut n: usize, digits: usize| {
        for _ in 0..digits {
            s.push(BASE45_ALPHABET[n % 45] as char);
            n /= 45;
        }
    };
    for &[a, b] in pairs {
        push(usize::from(a) * 256 + usize::from(b), 3);
    }
    if let [a] = rest {
        push(usize::from(*a), 2);
    }
    s
}

/// Decodes strict Base45: only the 45 alphabet characters (upper case), no group of one
/// character, no 3-character group above 65535 and no 2-character group above 255.
pub fn unbase45(s: &str) -> Option<Vec<u8>> {
    let value = |c: u8| BASE45_ALPHABET.iter().position(|&a| a == c);
    let (groups, rest) = s.as_bytes().as_chunks::<3>();
    let mut out = Vec::with_capacity(groups.len() * 2 + 1);
    for &[c, d, e] in groups {
        let n = value(c)? + value(d)? * 45 + value(e)? * 45 * 45;
        let n = u16::try_from(n).ok()?;
        out.extend_from_slice(&n.to_be_bytes());
    }
    match rest {
        [] => {}
        &[c, d] => out.push(u8::try_from(value(c)? + value(d)? * 45).ok()?),
        _ => return None,
    }
    Some(out)
}

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&sha256(bytes))
}

fn leb128(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// Length-value concatenation: each part prefixed with its unsigned LEB128 length.
pub fn lv_cat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.len() + 2).sum());
    for p in parts {
        leb128(p.len(), &mut out);
        out.extend_from_slice(p);
    }
    out
}

/// `N` bytes from the operating system's CSPRNG.
///
/// # Panics
/// If the OS has no randomness source. That cannot be recovered from in a security protocol,
/// and does not happen on Linux 3.17+ or Android.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b
}

/// A random 64-bit identifier as 16 lowercase hex characters (`kid`, epoch, event stream id).
pub fn random_id() -> String {
    hex(&random_bytes::<8>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base45_rfc9285_examples() {
        for (plain, enc) in [
            (&b"AB"[..], "BB8"),
            (b"Hello!!", "%69 VD92EX0"),
            (b"base-45", "UJCLQE7W581"),
            (b"ietf!", "QED8WEX0"),
            (b"", ""),
        ] {
            assert_eq!(base45(plain), enc);
            assert_eq!(unbase45(enc).as_deref(), Some(plain));
        }
        // RFC 9285 section 6: invalid input.
        assert_eq!(unbase45("GGW"), None); // 65536
        assert_eq!(unbase45("ZZZ"), None);
        assert_eq!(unbase45("A"), None);
        assert_eq!(unbase45(":Z"), None); // 2-char group above 255
        assert_eq!(unbase45("bb8"), None); // lower case is not Base45
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(unbase45(&base45(&all)).as_deref(), Some(&all[..]));
    }
}
