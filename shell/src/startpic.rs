//! The owner's start picture: a full-screen picture in place of the DTT OS boot screen while
//! the shell waits for the camera's services (docs/CONTRACTS.md "Start picture").
//!
//! The phone makes it ready to draw and camweb stores it; here it is only read, checked and
//! copied. The file is [`FILE_BYTES`] long: `DTTPIC01`, width and height (u16), the CRC-32 of
//! the pixels (u32), four zero bytes (all little-endian), then the pixels, row by row from the
//! top, 4 bits per colour as the overlay shows them (ARGB4444), two pixels in three bytes:
//! `R0G0 B0R1 G1B1`. Anything else (missing, short, damaged, another size) means the DTT OS
//! boot screen, as without a picture.

use std::io::Read as _;
use std::path::Path;

use crate::gfx::{Canvas, H, Rect, W};

const MAGIC: &[u8; 8] = b"DTTPIC01";
const HEADER: usize = 20;
/// Bytes of a row.
const ROW: usize = W as usize / 2 * 3;
/// The whole file: 688,148 bytes.
pub const FILE_BYTES: usize = HEADER + ROW * H as usize;

/// A checked picture.
pub struct StartPicture {
    file: Vec<u8>,
    /// Its checksum, which names it for the compositor.
    pub crc: u32,
}

impl StartPicture {
    /// Checks a whole file.
    pub fn parse(file: Vec<u8>) -> Option<StartPicture> {
        if file.len() != FILE_BYTES || &file[..8] != MAGIC {
            return None;
        }
        let crc = u32::from_le_bytes(file[12..16].try_into().ok()?);
        let size = [(W as u16).to_le_bytes(), (H as u16).to_le_bytes()].concat();
        (file[8..12] == size && file[16..HEADER] == [0; 4] && crc32(&file[HEADER..]) == crc)
            .then_some(StartPicture { file, crc })
    }

    /// Reads it from `path`.
    pub fn read(path: &Path) -> Option<StartPicture> {
        read_regular(path, FILE_BYTES).and_then(Self::parse)
    }

    /// Copies the part inside the clip onto the canvas.
    pub fn draw(&self, c: &mut Canvas) {
        let r = c.clip().intersect(&Rect::screen());
        for y in r.y..r.bottom() {
            let from = HEADER + y as usize * ROW;
            let row = &self.file[from..from + ROW];
            let to = (y * c.w) as usize * 4;
            for x in r.x..r.right() {
                let t = &row[x as usize / 2 * 3..][..3];
                let (red, green, blue) = if x % 2 == 0 {
                    (t[0] >> 4, t[0] & 15, t[1] >> 4)
                } else {
                    (t[1] & 15, t[2] >> 4, t[2] & 15)
                };
                let i = to + x as usize * 4;
                c.px[i..i + 4].copy_from_slice(&[red * 17, green * 17, blue * 17, 255]);
            }
        }
    }
}

/// Reads a file of camweb's directory, of at most `max` bytes. The shell is root, so only a
/// regular file is read, without waiting.
pub(crate) fn read_regular(path: &Path, max: usize) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    let len = usize::try_from(m.len()).ok().filter(|n| *n <= max)?;
    if !m.is_file() {
        return None;
    }
    let mut file = Vec::with_capacity(len + 1);
    f.take(max as u64 + 1).read_to_end(&mut file).ok()?;
    (file.len() <= max).then_some(file)
}

/// CRC-32 (IEEE), a table step a byte.
fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !data.iter().fold(!0u32, |c, b| {
        TABLE[((c ^ u32::from(*b)) & 255) as usize] ^ (c >> 8)
    })
}

/// A file as the phone makes it, from `pixel(x, y)` in 4-bit red, green and blue.
#[cfg(any(test, feature = "sim"))]
pub fn encode(pixel: impl Fn(i32, i32) -> [u8; 3]) -> Vec<u8> {
    let mut px = Vec::with_capacity(ROW * H as usize);
    for y in 0..H {
        for x in (0..W).step_by(2) {
            let ([r0, g0, b0], [r1, g1, b1]) = (pixel(x, y), pixel(x + 1, y));
            px.extend([r0 << 4 | g0, b0 << 4 | r1, g1 << 4 | b1]);
        }
    }
    let mut file = MAGIC.to_vec();
    file.extend((W as u16).to_le_bytes());
    file.extend((H as u16).to_le_bytes());
    file.extend(crc32(&px).to_le_bytes());
    file.extend([0; 4]);
    file.extend(px);
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::PixelFormat;

    /// The test picture of the contract (CONTRACTS "Start picture"); camweb and the app make
    /// the same one and know its checksum.
    fn vector(x: i32, y: i32) -> [u8; 3] {
        [(x / 56) as u8, (y / 32) as u8, ((x + y) % 16) as u8]
    }

    #[test]
    fn the_vector_is_the_contracts() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let p = StartPicture::parse(encode(vector)).unwrap();
        assert_eq!(p.crc, 0x085a_965d);
    }

    #[test]
    fn a_damaged_file_is_no_picture() {
        let good = encode(vector);
        assert_eq!(good.len(), FILE_BYTES);
        for (at, what) in [
            (0, "magic"),
            (8, "width"),
            (10, "height"),
            (12, "crc"),
            (17, "zero"),
            (FILE_BYTES - 1, "pixels"),
        ] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(StartPicture::parse(bad).is_none(), "{what}");
        }
        assert!(StartPicture::parse(good[..FILE_BYTES - 1].to_vec()).is_none());
        assert!(StartPicture::read(Path::new("/dev/null")).is_none());
        let dir = std::env::temp_dir().join(format!("startpic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, link) = (dir.join("p"), dir.join("l"));
        std::fs::write(&file, &good).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(StartPicture::read(&file).is_some());
        assert!(StartPicture::read(&link).is_none(), "no links");
        assert!(StartPicture::read(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the phone put into the file is what the overlay gets, bit for bit.
    #[test]
    fn pixels_reach_the_overlay_unchanged() {
        let p = StartPicture::parse(encode(vector)).unwrap();
        let mut c = Canvas::new(W, H);
        p.draw(&mut c);
        let mut fb = vec![0; (W * H * 2) as usize];
        PixelFormat::Argb4444.convert(&c, Rect::screen(), &mut fb, W as usize * 2);
        for (x, y) in [(0, 0), (1, 0), (57, 33), (895, 511), (894, 511)] {
            let i = ((y * W + x) * 2) as usize;
            let [r, g, b] = vector(x, y).map(u16::from);
            let v = u16::from_le_bytes([fb[i], fb[i + 1]]);
            assert_eq!(v, 0xf000 | r << 8 | g << 4 | b, "({x}, {y})");
        }
    }
}
