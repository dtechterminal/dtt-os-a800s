//! The per-camera hotspot passphrase (CONTRACTS "Hotspot passphrase"): 4 groups of 5 characters
//! from `23456789abcdefghjkmnpqrstuvwxyz`, joined by `-`, about 99 bits.

use std::fmt;
use std::io;

use crate::sys::Sys;

/// The 31 symbols (no `0`, `1`, `i`, `l`, `o`: easy to read off the camera display).
pub const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
const GROUPS: usize = 4;
const GROUP_LEN: usize = 5;
/// Length with the separators: 23.
pub const LEN: usize = GROUPS * GROUP_LEN + GROUPS - 1;

/// A hotspot passphrase in the CONTRACTS format. The only way to get one is [`Passphrase::new`]
/// or [`Passphrase::parse`], so a hotspot configuration can never be built without a valid
/// passphrase (the hotspot never runs open, UI-12).
#[derive(Clone, PartialEq, Eq)]
pub struct Passphrase(String);

impl Passphrase {
    /// A new random passphrase. Rejection sampling (bytes below 248 = 8 × 31) keeps every
    /// symbol equally likely.
    pub fn new(sys: &dyn Sys) -> io::Result<Passphrase> {
        let mut out = String::with_capacity(LEN);
        let mut n = 0;
        let mut buf = [0u8; 32];
        while n < GROUPS * GROUP_LEN {
            sys.fill_random(&mut buf)?;
            for &b in &buf {
                if n == GROUPS * GROUP_LEN {
                    break;
                }
                if usize::from(b) >= 248 {
                    continue;
                }
                if n > 0 && n % GROUP_LEN == 0 {
                    out.push('-');
                }
                out.push(char::from(ALPHABET[usize::from(b) % ALPHABET.len()]));
                n += 1;
            }
        }
        Ok(Passphrase(out))
    }

    /// Accepts only the exact CONTRACTS format (lower case, separators in place).
    pub fn parse(s: &str) -> Option<Passphrase> {
        is_valid(s).then(|| Passphrase(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// True for a string in the CONTRACTS format.
pub fn is_valid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == LEN
        && b.iter().enumerate().all(|(i, c)| {
            if i % (GROUP_LEN + 1) == GROUP_LEN {
                *c == b'-'
            } else {
                ALPHABET.contains(c)
            }
        })
}

impl fmt::Debug for Passphrase {
    /// Never prints the secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Passphrase(…)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeSys;

    #[test]
    fn format_and_distribution() {
        let sys = FakeSys::new();
        let mut counts = [0usize; 31];
        for _ in 0..2000 {
            let p = Passphrase::new(&sys).expect("random");
            assert!(is_valid(p.as_str()), "{}", p.as_str());
            for c in p.as_str().bytes().filter(|c| *c != b'-') {
                counts[ALPHABET.iter().position(|a| *a == c).expect("in alphabet")] += 1;
            }
        }
        // 40000 symbols over 31 bins: each about 1290; a modulo bias would show as ~1.3x.
        let (min, max) = (counts.iter().min().unwrap(), counts.iter().max().unwrap());
        assert!(*max < *min * 13 / 10, "{counts:?}");
    }

    #[test]
    fn parse_rules() {
        assert!(Passphrase::parse("k7m2p-xq4rt-9hnwe-c3vja").is_some());
        for bad in [
            "",
            "k7m2p-xq4rt-9hnwe-c3vj",
            "k7m2p-xq4rt-9hnwe-c3vjaa",
            "K7M2P-XQ4RT-9HNWE-C3VJA",
            "k7m2pxxq4rtx9hnwexc3vja",
            "k7m2p-xq4rt-9hnwe-c3vj1",
            "o7m2p-xq4rt-9hnwe-c3vja",
            "k7m2p-xq4rt-9hnwe-c3vj\n",
            "12345678",
        ] {
            assert!(Passphrase::parse(bad).is_none(), "{bad:?}");
        }
        assert_eq!(
            format!(
                "{:?}",
                Passphrase::parse("k7m2p-xq4rt-9hnwe-c3vja").unwrap()
            ),
            "Passphrase(…)"
        );
    }
}
