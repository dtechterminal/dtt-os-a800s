//! A baseline JPEG encoder for the U-Boot power-on logo (`png_out::uboot_logo`), simulator only:
//! JFIF, YCbCr 4:2:0 (16×16 MCUs: four luma blocks, one Cb, one Cr), 8-bit, the example
//! quantisation and Huffman tables of ITU-T T.81 Annex K, no restart markers. That is the format
//! of the stock logos U-Boot decodes (SOF0, sampling 0x22/0x11/0x11).

/// T.81 K.1 luminance quantisation, natural order.
const QY: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
/// T.81 K.2 chrominance quantisation, natural order.
const QC: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];
/// Zig-zag position -> natural index.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// T.81 K.3 Huffman tables: code counts per length 1..16, then the values.
const DC_Y_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_C_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_Y_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_Y_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const AC_C_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_C_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

/// Canonical codes (code, length) indexed by symbol, from counts and values (T.81 C.2).
fn codes(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut out = [(0u16, 0u8); 256];
    let mut code = 0u16;
    let mut k = 0;
    for (i, &n) in bits.iter().enumerate() {
        for _ in 0..n {
            out[vals[k] as usize] = (code, i as u8 + 1);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    out
}

/// Quantisation table scaled for `quality` (1..=100), the IJG scaling formula.
fn scale(q: &[u8; 64], quality: u32) -> [u8; 64] {
    let quality = quality.clamp(1, 100);
    let s = if quality < 50 {
        5000 / quality
    } else {
        200 - 2 * quality
    };
    q.map(|v| ((u32::from(v) * s + 50) / 100).clamp(1, 255) as u8)
}

struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits {
    fn put(&mut self, code: u16, len: u8) {
        for i in (0..len).rev() {
            self.acc = (self.acc << 1) | u32::from((code >> i) & 1);
            self.n += 1;
            if self.n == 8 {
                let b = self.acc as u8;
                self.out.push(b);
                if b == 0xff {
                    self.out.push(0); // byte stuffing
                }
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    fn flush(&mut self) {
        while self.n != 0 {
            self.put(1, 1); // pad with 1 bits
        }
    }
}

/// Bit length and the T.81 F.1.2.1 magnitude bits of a coefficient.
fn magnitude(v: i32) -> (u8, u16) {
    let a = v.unsigned_abs();
    let len = (32 - a.leading_zeros()) as u8;
    let bits = if v < 0 {
        (v - 1) as u16 & ((1u16 << len) - 1)
    } else {
        v as u16
    };
    (len, bits)
}

/// Forward DCT of an 8×8 block (values level-shifted by −128), then quantised in zig-zag order.
fn fdct_quant(block: &[f32; 64], q: &[u8; 64]) -> [i32; 64] {
    let mut out = [0i32; 64];
    let c = |k: usize| {
        if k == 0 {
            std::f32::consts::FRAC_1_SQRT_2
        } else {
            1.0
        }
    };
    let mut cos = [[0f32; 8]; 8];
    for (x, row) in cos.iter_mut().enumerate() {
        for (u, v) in row.iter_mut().enumerate() {
            *v = (((2 * x + 1) as f32) * u as f32 * std::f32::consts::PI / 16.0).cos();
        }
    }
    let mut coef = [0f32; 64];
    for v in 0..8 {
        for u in 0..8 {
            let mut s = 0.0;
            for y in 0..8 {
                for x in 0..8 {
                    s += block[y * 8 + x] * cos[x][u] * cos[y][v];
                }
            }
            coef[v * 8 + u] = 0.25 * c(u) * c(v) * s;
        }
    }
    for (k, &n) in ZIGZAG.iter().enumerate() {
        out[k] = (coef[n] / f32::from(q[n])).round() as i32;
    }
    out
}

/// Encodes `rgb` (`w*h*3` bytes, rows top down) as a baseline 4:2:0 JPEG.
pub fn encode(rgb: &[u8], w: u32, h: u32, quality: u32) -> Vec<u8> {
    assert_eq!(rgb.len(), (w * h * 3) as usize);
    let (qy, qc) = (scale(&QY, quality), scale(&QC, quality));
    let mut o = vec![0xff, 0xd8];
    // APP0 JFIF 1.01, no density, no thumbnail.
    o.extend_from_slice(&[
        0xff, 0xe0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
    ]);
    for (id, q) in [(0u8, &qy), (1, &qc)] {
        o.extend_from_slice(&[0xff, 0xdb, 0, 67, id]);
        o.extend(ZIGZAG.iter().map(|&n| q[n]));
    }
    o.extend_from_slice(&[0xff, 0xc0, 0, 17, 8]);
    o.extend_from_slice(&(h as u16).to_be_bytes());
    o.extend_from_slice(&(w as u16).to_be_bytes());
    o.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    for (class_id, bits, vals) in [
        (0x00u8, &DC_Y_BITS, &DC_VALS[..]),
        (0x10, &AC_Y_BITS, &AC_Y_VALS[..]),
        (0x01, &DC_C_BITS, &DC_VALS[..]),
        (0x11, &AC_C_BITS, &AC_C_VALS[..]),
    ] {
        let len = 2 + 1 + 16 + vals.len();
        o.extend_from_slice(&[0xff, 0xc4]);
        o.extend_from_slice(&(len as u16).to_be_bytes());
        o.push(class_id);
        o.extend_from_slice(bits);
        o.extend_from_slice(vals);
    }
    o.extend_from_slice(&[0xff, 0xda, 0, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let (dcy, acy) = (codes(&DC_Y_BITS, &DC_VALS), codes(&AC_Y_BITS, &AC_Y_VALS));
    let (dcc, acc) = (codes(&DC_C_BITS, &DC_VALS), codes(&AC_C_BITS, &AC_C_VALS));
    // YCbCr (JFIF), edges replicated past the picture.
    let px = |x: u32, y: u32| -> [f32; 3] {
        let i = ((y.min(h - 1) * w + x.min(w - 1)) * 3) as usize;
        let (r, g, b) = (
            f32::from(rgb[i]),
            f32::from(rgb[i + 1]),
            f32::from(rgb[i + 2]),
        );
        [
            0.299 * r + 0.587 * g + 0.114 * b,
            -0.168_736 * r - 0.331_264 * g + 0.5 * b + 128.0,
            0.5 * r - 0.418_688 * g - 0.081_312 * b + 128.0,
        ]
    };
    let mut bits = Bits {
        out: Vec::new(),
        acc: 0,
        n: 0,
    };
    let mut pred = [0i32; 3];
    let mut block = |bits: &mut Bits, b: &[f32; 64], comp: usize| {
        let (q, dc, ac) = if comp == 0 {
            (&qy, &dcy, &acy)
        } else {
            (&qc, &dcc, &acc)
        };
        let z = fdct_quant(b, q);
        let (len, m) = magnitude(z[0] - pred[comp]);
        pred[comp] = z[0];
        bits.put(dc[len as usize].0, dc[len as usize].1);
        bits.put(m, len);
        let mut run = 0;
        for &v in &z[1..] {
            if v == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                bits.put(ac[0xf0].0, ac[0xf0].1); // ZRL
                run -= 16;
            }
            let (len, m) = magnitude(v);
            let sym = (run << 4) | len as usize;
            bits.put(ac[sym].0, ac[sym].1);
            bits.put(m, len);
            run = 0;
        }
        if run > 0 {
            bits.put(ac[0].0, ac[0].1); // EOB
        }
    };
    for my in (0..h).step_by(16) {
        for mx in (0..w).step_by(16) {
            let mut ycc = [[[0f32; 3]; 16]; 16];
            for (y, row) in ycc.iter_mut().enumerate() {
                for (x, p) in row.iter_mut().enumerate() {
                    *p = px(mx + x as u32, my + y as u32);
                }
            }
            for (bx, by) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                let mut b = [0f32; 64];
                for y in 0..8 {
                    for x in 0..8 {
                        b[y * 8 + x] = ycc[by + y][bx + x][0] - 128.0;
                    }
                }
                block(&mut bits, &b, 0);
            }
            for comp in [1, 2] {
                let mut b = [0f32; 64];
                for y in 0..8 {
                    for x in 0..8 {
                        let s: f32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                            .iter()
                            .map(|(dx, dy)| ycc[2 * y + dy][2 * x + dx][comp])
                            .sum();
                        b[y * 8 + x] = s / 4.0 - 128.0;
                    }
                }
                block(&mut bits, &b, comp);
            }
        }
    }
    bits.flush();
    o.extend_from_slice(&bits.out);
    o.extend_from_slice(&[0xff, 0xd9]);
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnitude_bits_follow_t81() {
        assert_eq!(magnitude(0), (0, 0));
        assert_eq!(magnitude(1), (1, 1));
        assert_eq!(magnitude(-1), (1, 0));
        assert_eq!(magnitude(5), (3, 5));
        assert_eq!(magnitude(-5), (3, 2));
        assert_eq!(magnitude(-1023), (10, 0));
    }

    #[test]
    fn huffman_tables_are_canonical() {
        let dc = codes(&DC_Y_BITS, &DC_VALS);
        assert_eq!(dc[0], (0b00, 2));
        assert_eq!(dc[1], (0b010, 3));
        assert_eq!(dc[11], (0b1_1111_1110, 9));
        let ac = codes(&AC_Y_BITS, &AC_Y_VALS);
        assert_eq!(ac[0x00], (0b1010, 4)); // EOB
        assert_eq!(ac[0xf0], (0b111_1111_1001, 11)); // ZRL
    }

    #[test]
    fn headers_match_the_stock_logo_format() {
        let j = encode(&[200u8; 17 * 9 * 3], 17, 9, 92);
        assert_eq!(&j[..2], &[0xff, 0xd8]);
        assert!(j.ends_with(&[0xff, 0xd9]));
        let sof = j.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        assert_eq!(&j[sof + 5..sof + 9], &[0, 9, 0, 17]);
        assert_eq!(
            &j[sof + 9..sof + 19],
            &[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]
        );
        assert!(!j.windows(2).any(|w| w == [0xff, 0xc2]), "not progressive");
    }
}
