//! LEB128 integers and zigzag, as the pack stores coordinates and counts.

/// Appends `v`.
pub fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Appends a signed value (zigzag).
pub fn put_i(out: &mut Vec<u8>, v: i64) {
    put(out, ((v << 1) ^ (v >> 63)) as u64);
}

/// A cursor over bytes; every read is bounds-checked and a short buffer is `None`.
pub struct Cur<'a> {
    /// The bytes.
    pub b: &'a [u8],
    /// Read position.
    pub i: usize,
}

impl<'a> Cur<'a> {
    /// At the start of `b`.
    pub fn new(b: &'a [u8]) -> Cur<'a> {
        Cur { b, i: 0 }
    }
    /// Bytes left.
    pub fn left(&self) -> usize {
        self.b.len() - self.i
    }
    /// One unsigned value.
    pub fn get(&mut self) -> Option<u64> {
        let mut v = 0u64;
        let mut s = 0;
        loop {
            let x = *self.b.get(self.i)?;
            self.i += 1;
            v |= u64::from(x & 0x7f) << s;
            if x & 0x80 == 0 {
                return Some(v);
            }
            s += 7;
            if s > 63 {
                return None;
            }
        }
    }
    /// One signed value.
    pub fn get_i(&mut self) -> Option<i64> {
        let v = self.get()?;
        Some((v >> 1) as i64 ^ -((v & 1) as i64))
    }
    /// One byte.
    pub fn u8(&mut self) -> Option<u8> {
        let x = *self.b.get(self.i)?;
        self.i += 1;
        Some(x)
    }
    /// `n` bytes.
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }
    /// Little-endian `u32`.
    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    /// Little-endian `i32`.
    pub fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    /// Little-endian `u64`.
    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut b = Vec::new();
        for v in [
            0i64,
            1,
            -1,
            127,
            128,
            -129,
            i64::from(i32::MAX),
            i64::from(i32::MIN),
        ] {
            put_i(&mut b, v);
        }
        put(&mut b, u64::MAX);
        let mut c = Cur::new(&b);
        for v in [
            0i64,
            1,
            -1,
            127,
            128,
            -129,
            i64::from(i32::MAX),
            i64::from(i32::MIN),
        ] {
            assert_eq!(c.get_i(), Some(v));
        }
        assert_eq!(c.get(), Some(u64::MAX));
        assert_eq!(c.get(), None);
    }
}
