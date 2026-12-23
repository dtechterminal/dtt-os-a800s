//! Pre-renders the glyphs and the logo the hardware burn-in (OSD) uses, so the camera never
//! rasterises a font or a vector at run time (as the shell does, PLAN §7 rule 4). Only with
//! the `sigmastar` feature (the only build that includes the output); other builds do nothing.
//!
//! Inputs (OFL-1.1):
//! - `../app/phone/src/main/res/font/google_sans_flex.ttf`: Google Sans Flex, the app's
//!   font (licence `app/phone/src/main/assets/licenses/OFL-GoogleSansFlex.txt`), at the
//!   weights of [`FACES`].
//! - `../shell/assets/fonts/GoogleSans-{Bold,Regular}-dtt.ttf` and
//!   `../shell/assets/logo/dtt-logo-paths.json`: the DTT lockup (mark v3 + "DTT" 700 +
//!   "OS" 400), as the shell's boot screen draws it.
//!
//! Output: `$OUT_DIR/osd.bin` (8-bit coverage, concatenated) and `$OUT_DIR/osd.rs`.

#[cfg(feature = "sigmastar")]
use std::path::Path;

/// Characters the stamp uses: printable ASCII (dates with month and day names, units,
/// hemispheres) plus the degree sign and the middle dot; the performance card adds the en
/// dash of test names (`0–100 km/h`) and the minus sign.
#[cfg(feature = "sigmastar")]
fn charset() -> String {
    (0x20u8..=0x7e)
        .map(char::from)
        .chain(['°', '·', '\u{2013}', '\u{2212}'])
        .collect()
}

/// Faces: (name, font file, wght, px). Sizes follow the Dots "Clean" render, which is drawn
/// for 1080p: the rear (1080p) uses them as they are, the 4K front at twice the size.
#[cfg(feature = "sigmastar")]
const FACES: &[(&str, &str, f32, f32)] = &[
    ("SPEED_1080", GSF, 700.0, 84.0),
    ("TIME_1080", GSF, 600.0, 36.0),
    ("SMALL_1080", GSF, 450.0, 26.0),
    ("SPEED_4K", GSF, 700.0, 168.0),
    ("TIME_4K", GSF, 600.0, 72.0),
    ("SMALL_4K", GSF, 450.0, 52.0),
    ("WORD_BOLD_1080", GS_BOLD, 0.0, 30.0),
    ("WORD_REG_1080", GS_REG, 0.0, 30.0),
    ("WORD_BOLD_4K", GS_BOLD, 0.0, 60.0),
    ("WORD_REG_4K", GS_REG, 0.0, 60.0),
];

#[cfg(feature = "sigmastar")]
const GSF: &str = "app/phone/src/main/res/font/google_sans_flex.ttf";
#[cfg(feature = "sigmastar")]
const GS_BOLD: &str = "shell/assets/fonts/GoogleSans-Bold-dtt.ttf";
#[cfg(feature = "sigmastar")]
const GS_REG: &str = "shell/assets/fonts/GoogleSans-Regular-dtt.ttf";

/// Mark sizes (square, pixels): 4K front, 1080p rear.
#[cfg(feature = "sigmastar")]
const MARKS: &[(&str, u32)] = &[("MARK_4K", 72), ("MARK_1080", 36)];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "sigmastar")]
    {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let mut blob = Vec::new();
        let mut rs = String::new();
        render(&mut blob, &mut rs);
        std::fs::write(out.join("osd.bin"), &blob).unwrap();
        rs.push_str(
            "/// All bitmaps (8-bit coverage), concatenated.\npub static BLOB: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/osd.bin\"));\n",
        );
        std::fs::write(out.join("osd.rs"), rs).unwrap();
    }
}

#[cfg(feature = "sigmastar")]
fn render(blob: &mut Vec<u8>, rs: &mut String) {
    use std::fmt::Write as _;

    use ab_glyph::{Font as _, FontRef, PxScale, ScaleFont as _, VariableFont as _};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let all = charset();
    for (name, file, wght, px) in FACES {
        // The shell's Google Sans files are subset to the lockup's letters.
        let chars: &str = if file.contains("GoogleSans-") {
            "DTOS "
        } else if name.starts_with("SPEED") {
            // Speed; the performance card's timer and lap clock.
            "0123456789-.: "
        } else if name.starts_with("TIME") {
            // Time of day; the performance card's lap delta.
            "0123456789:-.+\u{2212} APM"
        } else {
            &all
        };
        let path = root.join(file);
        println!("cargo:rerun-if-changed={}", path.display());
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut font = FontRef::try_from_slice(&data).unwrap();
        if *wght > 0.0 {
            assert!(font.set_variation(b"wght", *wght), "{file}: no wght axis");
        }
        let scaled = font.as_scaled(PxScale::from(*px));
        let mut table = String::new();
        let mut digit_adv: f32 = 0.0;
        // In character order: the drawing code finds a glyph by binary search.
        let mut sorted: Vec<char> = chars.chars().collect();
        sorted.sort_unstable();
        sorted.dedup();
        for ch in sorted {
            let id = font.glyph_id(ch);
            let adv = scaled.h_advance(id);
            if ch.is_ascii_digit() {
                digit_adv = digit_adv.max(adv);
            }
            let g = id.with_scale_and_position(PxScale::from(*px), ab_glyph::point(0.0, 0.0));
            let (w, h, left, top, off) = match font.outline_glyph(g) {
                Some(og) => {
                    let b = og.px_bounds();
                    let (w, h) = (b.width() as u32, b.height() as u32);
                    let mut cov = vec![0u8; (w * h) as usize];
                    og.draw(|x, y, c| {
                        if x < w && y < h {
                            cov[(y * w + x) as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                        }
                    });
                    let off = blob.len();
                    blob.extend_from_slice(&cov);
                    (w, h, b.min.x as i32, b.min.y as i32, off)
                }
                None => (0, 0, 0, 0, blob.len()),
            };
            writeln!(
                table,
                "    Glyph {{ ch: {ch:?}, w: {w}, h: {h}, left: {left}, top: {top}, advance: {}, off: {off} }},",
                adv.round() as u32
            )
            .unwrap();
        }
        writeln!(
            rs,
            "/// {file} at {px} px.\npub static {name}: Face = Face {{ px: {}, ascent: {}, descent: {}, digit_advance: {}, glyphs: &[\n{table}] }};\n",
            *px as u32,
            scaled.ascent().round() as i32,
            scaled.descent().round() as i32,
            digit_adv.round() as u32,
        )
        .unwrap();
    }
    let logo = root.join("shell/assets/logo/dtt-logo-paths.json");
    println!("cargo:rerun-if-changed={}", logo.display());
    let json = std::fs::read_to_string(&logo).unwrap();
    for (name, size) in MARKS {
        let off = blob.len();
        blob.extend_from_slice(&raster_mark(&json, *size));
        writeln!(
            rs,
            "/// The DTT mark v3, {size}×{size}.\npub static {name}: Mark = Mark {{ size: {size}, off: {off} }};\n"
        )
        .unwrap();
    }
}

#[cfg(feature = "sigmastar")]
fn parse_path(d: &str, what: &str) -> tiny_skia::Path {
    let mut pb = tiny_skia::PathBuilder::new();
    for seg in svgtypes::SimplifyingPathParser::from(d) {
        match seg.unwrap_or_else(|e| panic!("{what}: {e}")) {
            svgtypes::SimplePathSegment::MoveTo { x, y } => pb.move_to(x as f32, y as f32),
            svgtypes::SimplePathSegment::LineTo { x, y } => pb.line_to(x as f32, y as f32),
            svgtypes::SimplePathSegment::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => pb.cubic_to(
                x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32,
            ),
            svgtypes::SimplePathSegment::Quadratic { x1, y1, x, y } => {
                pb.quad_to(x1 as f32, y1 as f32, x as f32, y as f32)
            }
            svgtypes::SimplePathSegment::ClosePath => pb.close(),
        }
    }
    pb.finish().unwrap_or_else(|| panic!("{what}: empty path"))
}

#[cfg(feature = "sigmastar")]
fn json_str<'a>(json: &'a str, key: &str) -> &'a str {
    let k = format!("\"{key}\": \"");
    let i = json.find(&k).unwrap_or_else(|| panic!("logo: no {key}")) + k.len();
    &json[i..i + json[i..].find('"').unwrap()]
}

#[cfg(feature = "sigmastar")]
fn json_num(json: &str, key: &str) -> f32 {
    let k = format!("\"{key}\": ");
    let i = json.find(&k).unwrap_or_else(|| panic!("logo: no {key}")) + k.len();
    let j = json[i..].find([',', '\n', '}']).unwrap() + i;
    json[i..j].trim().parse().unwrap()
}

/// The DTT mark: the ring (even-odd) plus the D and both Ts clipped by the clip circle, on a
/// 100-unit square (the same drawing as the shell's boot screen).
#[cfg(feature = "sigmastar")]
fn raster_mark(json: &str, size: u32) -> Vec<u8> {
    let s = size as f32 / 100.0;
    let tr = tiny_skia::Transform::from_scale(s, s);
    let mut ring = tiny_skia::Mask::new(size, size).unwrap();
    ring.fill_path(
        &parse_path(json_str(json, "d"), "logo ring"),
        tiny_skia::FillRule::EvenOdd,
        true,
        tr,
    );
    let mut letters = tiny_skia::Mask::new(size, size).unwrap();
    for k in ["D", "T1", "T2"] {
        letters.fill_path(
            &parse_path(json_str(json, k), k),
            tiny_skia::FillRule::Winding,
            true,
            tr,
        );
    }
    let clip = &json[json.find("\"clip\"").expect("logo: no clip")..];
    let circle = tiny_skia::PathBuilder::from_circle(
        json_num(clip, "cx"),
        json_num(clip, "cy"),
        json_num(clip, "r"),
    )
    .expect("logo clip circle");
    letters.intersect_path(&circle, tiny_skia::FillRule::Winding, true, tr);
    ring.data()
        .iter()
        .zip(letters.data())
        .map(|(a, b)| (*a).max(*b))
        .collect()
}
