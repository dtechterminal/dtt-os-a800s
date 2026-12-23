//! A cheap hash for maps keyed by numbers the pack itself hands out (edge and page numbers).
//! The standard SipHash guards against chosen keys, which these are not, and costs several
//! hundred instructions a lookup on the camera's 32-bit CPU.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Multiplies the key by a large odd number and folds the halves.
#[derive(Clone, Copy, Default)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0 ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }
}

/// A map keyed by ids.
pub type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_spread() {
        // Consecutive ids must not share their low or their high bits.
        let h = |v: u32| {
            let mut x = IdHasher::default();
            x.write_u32(v);
            x.finish()
        };
        let low: std::collections::HashSet<u64> = (0..4096).map(|v| h(v) & 0xfff).collect();
        let high: std::collections::HashSet<u64> = (0..4096).map(|v| (h(v) >> 25) & 0x7f).collect();
        assert!(low.len() > 2400, "{}", low.len());
        assert_eq!(high.len(), 128);
        let mut m: IdMap<u32, u32> = IdMap::default();
        m.insert(7, 1);
        assert_eq!(m.get(&7), Some(&1));
    }
}
