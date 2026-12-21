//! Simulator frames as PNG: the frame buffer (read back from its real pixel format) blended
//! over a stand-in for the hardware video layer, as the panel would show it.

use std::io;
use std::path::Path;

use crate::dots::{REAR_INSET, REAR_INSET_STOPPED};
use crate::gfx::{H, Rect, W};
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

/// Stand-in for the rear picture in `r`: a darker road and a car.
fn rear_px(r: Rect, x: i32, y: i32) -> [u8; 3] {
    let (lx, ly) = ((x - r.x) * 284 / r.w, (y - r.y) * 160 / r.h);
    if (100..184).contains(&lx) && (66..124).contains(&ly) {
        return [150, 40, 40];
    }
    if ly < 56 {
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
                let inside = |r: Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
                let base = match video {
                    VideoLayout::Off | VideoLayout::Sleep => [0, 0, 0],
                    VideoLayout::Front => front_px(x, y),
                    VideoLayout::Rear => rear_px(Rect::screen(), x, y),
                    VideoLayout::FrontRear if inside(REAR_INSET) => rear_px(REAR_INSET, x, y),
                    VideoLayout::FrontRearHigh if inside(REAR_INSET_STOPPED) => {
                        rear_px(REAR_INSET_STOPPED, x, y)
                    }
                    VideoLayout::FrontRear | VideoLayout::FrontRearHigh => front_px(x, y),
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

/// Portrait size of the panel's scan-out, as U-Boot's `bootlogo` takes its JPEGs (stock MISC
/// `boot0_480x854.jpg`: 480×854, baseline, 4:2:0).
pub const LOGO_W: u32 = 480;
/// See [`LOGO_W`].
pub const LOGO_H: u32 = 854;

/// The power-on logo for MISC (`screens::boot_logo`) as U-Boot draws it ([`uboot_picture`]).
pub fn uboot_logo(path: &Path) -> io::Result<()> {
    uboot_picture(crate::screens::boot_logo(), path)
}

/// The power-on logo and every MISC update picture (`screens::MiscPicture`) into `dir`, under
/// their MISC file names.
pub fn misc_pictures(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    uboot_logo(&dir.join("boot0_480x854.jpg"))?;
    for p in crate::screens::MiscPicture::ALL {
        uboot_picture(p.widgets(), &dir.join(p.file_name()))?;
    }
    Ok(())
}

/// A MISC picture as U-Boot draws it: the 896×512 scene of `widgets` scaled by 480/512 onto
/// the 854×480 landscape panel, centred on black, then turned a quarter turn anticlockwise into
/// the 480×854 portrait scan-out (the stock JPEGs read bottom to top).
pub fn uboot_picture(widgets: Vec<crate::widget::Widget>, path: &Path) -> io::Result<()> {
    let mut c = crate::gfx::Canvas::new(W, H);
    let mut comp = crate::widget::Compositor::default();
    comp.compose(&mut c, crate::screens::BOOT_BG, widgets, true);
    let (lw, lh) = (LOGO_H as i32, LOGO_W as i32);
    let k = H as f32 / lh as f32;
    let sw = (W as f32 / k).round() as i32;
    let x0 = (lw - sw) / 2;
    let sample = |x: f32, y: f32| -> [f32; 3] {
        // Bilinear, in the scene's pixels.
        let (x, y) = (x.clamp(0.0, (W - 1) as f32), y.clamp(0.0, (H - 1) as f32));
        let (xi, yi) = (x.floor() as i32, y.floor() as i32);
        let (fx, fy) = (x - xi as f32, y - yi as f32);
        let mut out = [0.0; 3];
        for (dx, dy, wgt) in [
            (0, 0, (1.0 - fx) * (1.0 - fy)),
            (1, 0, fx * (1.0 - fy)),
            (0, 1, (1.0 - fx) * fy),
            (1, 1, fx * fy),
        ] {
            let p = c.pixel((xi + dx).min(W - 1), (yi + dy).min(H - 1));
            for i in 0..3 {
                out[i] += p[i] as f32 * wgt;
            }
        }
        out
    };
    let mut rgb = vec![0u8; (LOGO_W * LOGO_H * 3) as usize];
    for py in 0..LOGO_H as i32 {
        for px in 0..LOGO_W as i32 {
            // Portrait (px, py) shows landscape (lx, ly) = (lw − 1 − py, px).
            let (lx, ly) = (lw - 1 - py, px);
            let sx = lx - x0;
            if sx < 0 || sx >= sw {
                continue;
            }
            let v = sample((sx as f32 + 0.5) * k - 0.5, (ly as f32 + 0.5) * k - 0.5);
            let o = ((py * LOGO_W as i32 + px) * 3) as usize;
            for i in 0..3 {
                rgb[o + i] = v[i].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    std::fs::write(path, crate::jpeg::encode(&rgb, LOGO_W, LOGO_H, 92))
}
