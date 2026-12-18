//! Simulator frames as PNG: the frame buffer (read back from its real pixel format) blended
//! over a stand-in for the hardware video layer, as the panel would show it.

use std::io;
use std::path::Path;

use crate::gfx::{H, W};
use crate::screens::REAR_PIP;
use crate::shell::VideoLayout;
use crate::sim::Panel;

/// Stand-in for the front camera picture (sky, road, lane marks). Drawn only in the simulator.
fn front_px(x: i32, y: i32) -> [u8; 3] {
    let horizon = 230;
    if y < horizon {
        let t = y as f32 / horizon as f32;
        return [
            (120.0 + 60.0 * t) as u8,
            (150.0 + 50.0 * t) as u8,
            (190.0 + 30.0 * t) as u8,
        ];
    }
    let t = (y - horizon) as f32 / (H - horizon) as f32;
    let half = 40.0 + t * 520.0;
    let cx = W as f32 / 2.0;
    let dx = (x as f32 - cx).abs();
    if dx < half {
        let lane = (dx - half * 0.33).abs() < 2.0 + t * 6.0
            && ((y as f32 * (1.0 + t * 2.0)) as i32 / 18) % 2 == 0;
        if lane {
            return [235, 235, 225];
        }
        let g = (70.0 + 30.0 * t) as u8;
        return [g, g, g + 4];
    }
    [(70.0 + 20.0 * t) as u8, (100.0 + 20.0 * t) as u8, 60]
}

/// Stand-in for the rear picture: a darker road and a car.
fn rear_px(x: i32, y: i32) -> [u8; 3] {
    let (lx, ly) = (x - REAR_PIP.x, y - REAR_PIP.y);
    if (90..166).contains(&lx) && (60..112).contains(&ly) {
        return [150, 40, 40];
    }
    if ly < 50 {
        [90, 105, 130]
    } else {
        [55, 55, 60]
    }
}

/// Writes what the panel shows to `path`.
pub fn write(panel: &Panel, video: VideoLayout, path: &Path) -> io::Result<()> {
    let bpp = panel.format.bpp();
    let mut rgb = vec![0u8; (W * H * 3) as usize];
    if panel.on {
        for y in 0..H {
            for x in 0..W {
                let base = match video {
                    VideoLayout::Off => [0, 0, 0],
                    VideoLayout::Front => front_px(x, y),
                    VideoLayout::FrontRear => {
                        if x >= REAR_PIP.x
                            && x < REAR_PIP.right()
                            && y >= REAR_PIP.y
                            && y < REAR_PIP.bottom()
                        {
                            rear_px(x, y)
                        } else {
                            front_px(x, y)
                        }
                    }
                };
                let i = (y * W + x) as usize;
                let o = panel.format.read(&panel.fb[i * bpp..i * bpp + bpp]);
                let a = o[3] as u32;
                let dim = if panel.dim { 6 } else { 10 };
                for c in 0..3 {
                    let v = (o[c] as u32 * a + base[c] as u32 * (255 - a)) / 255;
                    rgb[i * 3 + c] = (v * dim / 10) as u8;
                }
            }
        }
    }
    let f = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(io::BufWriter::new(f), W as u32, H as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    let mut w = enc.write_header().map_err(io::Error::other)?;
    w.write_image_data(&rgb).map_err(io::Error::other)?;
    Ok(())
}
