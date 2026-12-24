//! Pre-renders every glyph and icon the camera display uses (PLAN §7 rule 4), so the camera
//! never rasterises a font or a vector at run time.
//!
//! Inputs (fonts and icons Apache-2.0 or OFL-1.1, see `assets/fonts/`, `assets/icons/LICENSE`):
//! - `assets/fonts/Roboto-{Medium,Bold}-subset.ttf`: Roboto 2.138 (googlefonts/roboto),
//!   subset to Latin-1 plus a few punctuation marks (README "Assets").
//! - `assets/icons/*.svg`: Material Symbols Rounded, 24 px masters (google/material-design-icons).
//! - `assets/fonts/GoogleSans-{Bold,Regular}-dtt.ttf`: Google Sans 14.000 (OFL-1.1,
//!   `assets/fonts/OFL-GoogleSans.txt`), instanced at wght 700/400 and subset to "DTOS ".
//! - `assets/logo/dtt-logo-paths.json`: the DTT mark v3 (owner approved 2026-12-11), copied
//!   from the M3 tree (`dtt-os/assets/logo`).
//! - `assets/fonts/GoogleSansFlex-dtt.ttf`: Google Sans Flex 5.000 (OFL-1.1,
//!   `assets/fonts/OFL-GoogleSansFlex.txt`), the camera's one typeface (owner, 19 Dec 2026: Google
//!   Sans in place of the Two dots boards' Roboto Flex). A variable font (opsz, wght, wdth); every Two dots text
//!   style is an instance of it, made here: `wght` and `wdth` as the design's CSS sets them and
//!   `opsz` at the pixel size (CSS `font-optical-sizing: auto`). Advances and kerning come from
//!   rustybuzz shaping that instance (GPOS `kern`), outlines from ab_glyph.
//! - `i18n/*.txt`: the translated texts, and `assets/fonts/{RobotoFlex-cyrillic,
//!   NotoSansDevanagari-dtt,Vazirmatn-dtt}.ttf` for their letters (`build_i18n.rs`).
//!
//! Output: `$OUT_DIR/assets.bin` (glyphs as run-length coded 4-bit coverage, icons as plain
//! coverage, concatenated) and `$OUT_DIR/assets.rs` (glyph, kerning and icon tables pointing into
//! the blob, plus the `Font` and `Icon` enums).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ab_glyph::{Font as _, FontRef, PxScale, ScaleFont as _, VariableFont as _};

mod build_i18n;
use build_i18n::parse::LANGUAGES;

/// Latin-1 printable plus the punctuation the UI text uses.
fn full_charset() -> Vec<char> {
    let mut v: Vec<char> = (0x20u32..=0x7e)
        .chain(0xa0..=0xff)
        .filter_map(char::from_u32)
        .collect();
    v.extend(['–', '—', '‘', '’', '“', '”', '•', '…', '−', '›']);
    v
}

struct FontSpec {
    name: &'static str,
    file: &'static str,
    px: f32,
    chars: Charset,
    /// Variable-font instance (Google Sans Flex); `None` for the static fonts.
    var: Option<Var>,
}

/// One instance of the variable font, as the design's CSS sets it.
struct Var {
    wght: f32,
    wdth: f32,
    /// CSS `letter-spacing` in em (added after every character).
    track_em: f32,
    /// CSS `font-variant-numeric: tabular-nums` (the `tnum` feature): Google Sans Flex's
    /// default digits are proportional.
    tnum: bool,
}

enum Charset {
    /// Latin-1 and the punctuation above: styles that may show a phone's name.
    Full,
    /// Printable ASCII and the punctuation the UI's own strings use.
    Text,
    Only(&'static str),
}

/// Key words: capitals, digits and the `p` of a resolution (`2160p`).
const KEY: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 p°?-–:./…";
/// The note under the Clock view (`REAR LOWERED TO 720p · HOT 79°`).
const NOTE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 p°·-:…";
/// Sentences written into the firmware (no numbers, names or other data).
const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz .,'’-";

/// A Two dots text style: Google Sans Flex at `px` with `wght`, `wdth` and letter spacing (em).
const fn flex(
    name: &'static str,
    px: f32,
    wght: f32,
    wdth: f32,
    track_em: f32,
    chars: Charset,
    tnum: bool,
) -> FontSpec {
    FontSpec {
        name,
        file: "GoogleSansFlex-dtt.ttf",
        px,
        chars,
        var: Some(Var {
            wght,
            wdth,
            track_em,
            tnum,
        }),
    }
}

/// Styles only the MISC update pictures use. Those pictures are made on the build machine
/// (`shell-sim --misc-pictures DIR`, feature `sim`) and go to the MISC partition as JPEGs; the camera's
/// shell never draws them. A build without `sim` (the camera's) gets these styles with no
/// glyphs, which keeps 90 KB of bitmaps (about 36 KB gzipped) out of the slot.
const SIM_ONLY: &[&str] = &["M28", "B48"];

/// The fixed set of text styles. Sizes are CSS pixels on the 896×512 panel (2× the design
/// canvas, which draws the display at 448×256).
const FONTS: &[FontSpec] = &[
    // ---- The boot screen and the MISC pictures (Roboto).
    // Boot captions, small print.
    FontSpec {
        name: "M22",
        file: "Roboto-Medium-subset.ttf",
        px: 22.0,
        chars: Charset::Full,
        var: None,
    },
    // MISC picture body text.
    FontSpec {
        name: "M28",
        file: "Roboto-Medium-subset.ttf",
        px: 28.0,
        chars: Charset::Full,
        var: None,
    },
    // MISC picture titles.
    FontSpec {
        name: "B48",
        file: "Roboto-Bold-subset.ttf",
        px: 48.0,
        chars: Charset::Full,
        var: None,
    },
    // "DTT OS" on the boot screen (the M3 lockup: Google Sans 700 and 400, 24 px at 240 lines).
    FontSpec {
        name: "Gsb52",
        file: "GoogleSans-Bold-dtt.ttf",
        px: 52.0,
        chars: Charset::Only("DTOS "),
        var: None,
    },
    FontSpec {
        name: "Gsr52",
        file: "GoogleSans-Regular-dtt.ttf",
        px: 52.0,
        chars: Charset::Only("DTOS "),
        var: None,
    },
    // ---- Two dots (design/canvas `Dots-*`): Google Sans Flex instances, named by role and size.
    // Labels in capitals: 700, wdth 90, letter spacing 0.1 em.
    flex(
        "Caps16",
        16.0,
        700.0,
        90.0,
        0.1,
        Charset::Only("REAR"),
        false,
    ),
    flex("Caps20", 20.0, 700.0, 90.0, 0.1, Charset::Text, false),
    flex("Caps22", 22.0, 700.0, 90.0, 0.1, Charset::Text, false),
    flex("Caps26", 26.0, 700.0, 90.0, 0.1, Charset::Only(NOTE), false),
    flex(
        "Caps34",
        34.0,
        700.0,
        90.0,
        0.1,
        Charset::Only("KMPH/"),
        false,
    ),
    // The small line under a key word.
    flex("Sub20", 20.0, 500.0, 100.0, 0.0, Charset::Text, false),
    // The same for translations too long for it.
    flex("Sub17", 17.0, 500.0, 92.0, 0.0, Charset::Only(" "), false),
    // Lines of text: 500, wdth 92. Line23 (column lines) also shows phone names.
    flex("Line23", 23.0, 500.0, 92.0, 0.0, Charset::Full, false),
    flex("Line24", 24.0, 500.0, 92.0, 0.0, Charset::Text, false),
    flex("Line26", 26.0, 500.0, 92.0, 0.0, Charset::Text, false),
    flex("Line28", 28.0, 500.0, 92.0, 0.0, Charset::Text, false),
    // Leading lines: 600 to 700, wdth 75 to 88.
    flex("Lead30", 30.0, 600.0, 80.0, 0.0, Charset::Text, false),
    flex(
        "Lead30w",
        30.0,
        600.0,
        88.0,
        0.0,
        Charset::Only(LETTERS),
        false,
    ),
    flex(
        "Lead34",
        34.0,
        600.0,
        80.0,
        0.0,
        Charset::Only(LETTERS),
        false,
    ),
    flex(
        "Lead36",
        36.0,
        600.0,
        80.0,
        0.0,
        Charset::Only(LETTERS),
        false,
    ),
    flex("Lead40", 40.0, 600.0, 75.0, 0.0, Charset::Text, false),
    flex("Lead46", 46.0, 600.0, 75.0, 0.0, Charset::Text, false),
    flex(
        "Lead46b",
        46.0,
        700.0,
        75.0,
        0.0,
        Charset::Only(LETTERS),
        false,
    ),
    // Values beside a label in the top band (CARD 62%).
    flex(
        "Num40",
        40.0,
        500.0,
        70.0,
        0.0,
        Charset::Only("0123456789%°–- "),
        true,
    ),
    // The clock in the top band, and the speed beside it.
    flex(
        "Clock52",
        52.0,
        500.0,
        60.0,
        0.0,
        Charset::Only("0123456789–- "),
        true,
    ),
    // Key words: 800, wdth 45.
    flex("Key50", 50.0, 800.0, 45.0, 0.0, Charset::Only(KEY), false),
    // Key words of translations too long for Key50.
    flex("Key36", 36.0, 800.0, 45.0, 0.0, Charset::Only(" "), false),
    flex(
        "Key64",
        64.0,
        800.0,
        45.0,
        0.0,
        Charset::Only("FRONTREA "),
        false,
    ),
    // A setting's value in its column (2160p).
    flex(
        "Value72",
        72.0,
        300.0,
        70.0,
        0.0,
        Charset::Only("0123456789 abcdefghijklmnopqrstuvwxyzLSCONMKV/–-."),
        true,
    ),
    // Signal words: 900, wdth 40 to 50.
    flex(
        "Head84",
        84.0,
        900.0,
        40.0,
        0.0,
        Charset::Only("ABCDEFGHIJKLMNOPQRSTUVWXYZ "),
        false,
    ),
    flex(
        "Head130",
        130.0,
        900.0,
        40.0,
        0.0,
        Charset::Only("ABCDEFGHIJKLMNOPQRSTUVWXYZ ?"),
        false,
    ),
    flex(
        "Head164",
        164.0,
        900.0,
        40.0,
        0.0,
        Charset::Only("TOH0123456789° "),
        false,
    ),
    flex(
        "Head236",
        236.0,
        900.0,
        40.0,
        0.0,
        Charset::Only("HOT0123456789° "),
        false,
    ),
    flex(
        "Head244",
        244.0,
        900.0,
        50.0,
        0.0,
        Charset::Only("SAVED"),
        false,
    ),
    // Performance numerals (`perf::style::NUMERAL`: speed, times, the lap delta).
    flex(
        "Perf104",
        104.0,
        700.0,
        80.0,
        0.0,
        Charset::Only("0123456789 -+−.:–"),
        true,
    ),
    // The pairing code.
    flex(
        "Code200",
        200.0,
        700.0,
        80.0,
        0.0,
        Charset::Only("0123456789 "),
        true,
    ),
    // The Clock and Speed views: 300, wdth 60.
    flex(
        "Clock300",
        300.0,
        300.0,
        60.0,
        0.0,
        Charset::Only("0123456789"),
        true,
    ),
    flex(
        "Speed400",
        400.0,
        300.0,
        60.0,
        0.0,
        Charset::Only("0123456789–"),
        true,
    ),
];

/// Icon sizes in pixels: the boot screen's steps and the MISC pictures' keys at 32, the MISC
/// pictures' marks at 96.
const SMALL: &[u32] = &[32];
/// The DTT mark on the boot screen: the M3's 0.92 px per mark unit, scaled to the 512-pixel panel.
const MARK_PX: u32 = 192;
const ALERT: &[&str] = &["check", "close"];
/// The speed-camera badge over the driving views (`dots::speedcam_badge`).
const BADGE: &[&str] = &["speed_camera"];
const BADGE_PX: u32 = 64;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets");

    let sim = std::env::var_os("CARGO_FEATURE_SIM").is_some();
    let mut blob: Vec<u8> = Vec::new();
    let mut rs = String::new();
    rs.push_str("// Generated by build.rs. Do not edit.\n\n");

    // ------------------------------------------------------------------ texts
    let styles = FONTS.iter().filter_map(|f| {
        f.var.as_ref().map(|v| build_i18n::Style {
            name: f.name,
            px: f.px,
            wght: v.wght,
            wdth: v.wdth,
            track: v.track_em * f.px,
            tnum: v.tnum,
        })
    });
    let mut texts = build_i18n::Built::new(&dir, styles.collect());
    std::fs::write(out.join("texts.rs"), texts.tables()).unwrap();

    // ------------------------------------------------------------------ fonts
    let mut font_names = Vec::new();
    let mut font_items = String::new();
    // Each other language's glyphs and kerning beyond the styles' own characters, over all
    // styles: tables, bitmaps.
    let mut packs = vec![(Vec::<u8>::new(), Vec::<u8>::new()); LANGUAGES.len() - 1];
    let mut styles = String::new();
    for spec in FONTS {
        let bytes = std::fs::read(dir.join("assets/fonts").join(spec.file)).expect("font file");
        let mut font = FontRef::try_from_slice(&bytes).expect("font parse");
        let mut hb = rustybuzz::Face::from_slice(&bytes, 0).expect("font parse (rustybuzz)");
        let track = spec.var.as_ref().map_or(0.0, |v| v.track_em * spec.px);
        if let Some(v) = &spec.var {
            // CSS font-optical-sizing: auto sets opsz to the size in CSS pixels.
            let opsz = spec.px.clamp(8.0, 144.0);
            let axes = [(*b"wght", v.wght), (*b"wdth", v.wdth), (*b"opsz", opsz)];
            for (tag, val) in axes {
                assert!(font.set_variation(&tag, val), "{}: no axis", spec.name);
            }
            let vars: Vec<rustybuzz::Variation> = axes
                .iter()
                .map(|(tag, val)| rustybuzz::Variation {
                    tag: rustybuzz::ttf_parser::Tag::from_bytes(tag),
                    value: *val,
                })
                .collect();
            hb.set_variations(&vars);
        }
        // CSS font-size is the em size; ab_glyph's PxScale is ascent − descent.
        let upem = font.units_per_em().expect("units per em");
        let h = font.ascent_unscaled() - font.descent_unscaled();
        let scale = PxScale::from(spec.px * h / upem);
        let sf = font.as_scaled(scale);
        let px_per_unit = spec.px / upem;
        // The glyph and advance the shaper picks for `s` (one character or a pair).
        let features: Vec<rustybuzz::Feature> = spec
            .var
            .as_ref()
            .filter(|v| v.tnum)
            .map(|_| {
                rustybuzz::Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(b"tnum"), 1, ..)
            })
            .into_iter()
            .collect();
        let shape = |s: &str| {
            let mut buf = rustybuzz::UnicodeBuffer::new();
            buf.push_str(s);
            // WebKit shapes the spaces between words on their own, so `tnum` never reaches
            // them (the board's `482 913` has a plain space between tabular digits).
            let feats: &[rustybuzz::Feature] = if s == " " { &[] } else { &features };
            let out = rustybuzz::shape(&hb, feats, buf);
            out.glyph_infos()
                .iter()
                .zip(out.glyph_positions())
                .map(|(i, p)| (i.glyph_id as u16, p.x_advance as f32 * px_per_unit))
                .collect::<Vec<_>>()
        };
        let chars: Vec<char> = match spec.chars {
            // The static Roboto subsets predate `›` (README "Assets").
            Charset::Full => full_charset()
                .into_iter()
                .filter(|c| spec.var.is_some() || *c != '›')
                .collect(),
            Charset::Text => (0x20u8..=0x7e)
                .map(char::from)
                .chain("°·›–—‘’“”…•−".chars())
                .collect(),
            Charset::Only(s) => s.chars().collect(),
        };
        // What a pack can count on: the same in every firmware with the same `STYLES`.
        let fixed: BTreeSet<char> = chars.iter().copied().collect();
        let var = spec.var.as_ref();
        let axes = var.map(|v| (v.wght, v.wdth, v.track_em, v.tnum));
        styles += &format!(
            "{} {} {} {axes:?} {fixed:?};",
            spec.name, spec.file, spec.px
        );
        let chars = if !sim && SIM_ONLY.contains(&spec.name) {
            Vec::new()
        } else {
            chars
        };
        // What the style always has: the interface's own set, and what the English texts need.
        let mut base: BTreeSet<char> = chars.iter().copied().collect();
        base.extend(texts.needs(0, spec.name));
        // Two dots styles: edge coverage lifted a little (γ 0.75), which brings the
        // pre-rendered text to the weight the boards show (measured against WebKit renders
        // of the Dots boards: smallest difference).
        let gamma = if spec.var.is_some() { 0.75 } else { 1.0 };
        let own = |ch: char| ch.is_ascii() || chars.contains(&ch);
        let glyph = |texts: &build_i18n::Built, ch: char| {
            let (adv, raster) = if own(ch) {
                let (gid, adv) = if spec.var.is_some() {
                    let g = shape(&ch.to_string());
                    let n = g.len();
                    assert_eq!(n, 1, "{}: {ch:?} shapes to {n} glyphs", spec.name);
                    (ab_glyph::GlyphId(g[0].0), g[0].1)
                } else {
                    let gid = font.glyph_id(ch);
                    (gid, sf.h_advance(gid))
                };
                if gid.0 == 0 && ch != ' ' {
                    panic!("font {} has no glyph for {:?}", spec.file, ch);
                }
                let (h, v) = (sf.h_scale_factor(), sf.v_scale_factor());
                (adv, raster_glyph(&font, gid, h, v))
            } else {
                let (adv, curves) = texts.shape(spec.name, &texts.source(ch));
                (adv, raster_curves(&curves))
            };
            // As it is written below, so a pack has the same number.
            let adv: f32 = format!("{adv:.3}").parse().unwrap();
            let (x0, y0, w, h, cov) = raster.unwrap_or_default();
            let buf: Vec<u8> = cov
                .iter()
                .map(|c| (c.clamp(0.0, 1.0).powf(gamma) * 255.0 + 0.5) as u8)
                .collect();
            let rle = match w {
                0 => Vec::new(),
                w => rle_encode(&buf, w as usize),
            };
            (adv, [x0, y0, w as i32, h as i32], rle)
        };
        let mut glyphs = String::new();
        for &ch in &base {
            let (adv, [x0, y0, w, h], rle) = glyph(&texts, ch);
            let (off, len) = (blob.len(), rle.len());
            writeln!(
                glyphs,
                "        Glyph {{ ch: {ch:?}, adv: {adv:.3}, x0: {x0}, y0: {y0}, w: {w}, h: {h}, off: {off}, len: {len} }},",
            )
            .unwrap();
            blob.extend_from_slice(&rle);
        }
        // Kerning in 1/64 px among printable ASCII and `°` `·` (the UI's own strings), for the
        // pairs with a character of `new` in them; and the texts' other pairs.
        let near = |c: &char| c.is_ascii_graphic() || *c == ' ' || matches!(c, '°' | '·');
        let kerns =
            |texts: &mut build_i18n::Built, lang, set: &BTreeSet<char>, new: &BTreeSet<char>| {
                let mut kerns: BTreeMap<(u32, u32), i16> = BTreeMap::new();
                let ascii: Vec<char> = set.iter().copied().filter(near).collect();
                let adv: BTreeMap<char, f32> = match spec.var {
                    Some(_) => ascii
                        .iter()
                        .map(|c| (*c, shape(&c.to_string())[0].1))
                        .collect(),
                    None => BTreeMap::new(),
                };
                for &a in &ascii {
                    for &b in &ascii {
                        if !new.contains(&a) && !new.contains(&b) {
                            continue;
                        }
                        let k = if spec.var.is_some() {
                            // No kerning across a space: WebKit shapes word by word.
                            if a == ' ' || b == ' ' {
                                continue;
                            }
                            let g = shape(&format!("{a}{b}"));
                            if g.len() == 2 { g[0].1 - adv[&a] } else { 0.0 }
                        } else {
                            sf.kern(font.glyph_id(a), font.glyph_id(b))
                        };
                        if k.abs() >= 0.5 {
                            kerns.insert((a as u32, b as u32), (k * 64.0).round() as i16);
                        }
                    }
                }
                if spec.var.is_some() {
                    for (a, b, k) in texts.kerns(lang, spec.name) {
                        kerns.insert((a as u32, b as u32), (k * 64.0).round() as i16);
                    }
                }
                kerns
            };
        let always = kerns(&mut texts, 0, &base, &base);
        // What each language needs beside that, into its pack (`src/pack.rs` reads it).
        for (i, pack) in packs.iter_mut().enumerate() {
            let need = texts.needs(i + 1, spec.name);
            let more: BTreeSet<char> = need.difference(&fixed).copied().collect();
            let pairs = kerns(&mut texts, i + 1, &(&fixed | &more), &more);
            let u16_of = |n: usize| u16::try_from(n).expect("a pack's numbers have 16 bits");
            let head = &mut pack.0;
            head.extend(u16_of(more.len()).to_le_bytes());
            head.extend(u16_of(pairs.len()).to_le_bytes());
            for &ch in &more {
                let (adv, place, rle) = glyph(&texts, ch);
                head.extend(u16_of(ch as usize).to_le_bytes());
                head.extend(adv.to_le_bytes());
                for n in place {
                    head.extend(i16::try_from(n).unwrap().to_le_bytes());
                }
                head.extend(u16_of(rle.len()).to_le_bytes());
                pack.1.extend(rle);
            }
            for ((a, b), k) in pairs {
                head.extend(u16_of(a as usize).to_le_bytes());
                head.extend(u16_of(b as usize).to_le_bytes());
                head.extend(k.to_le_bytes());
            }
        }
        let table = |far: bool| {
            let ty = if far { "FarKern" } else { "Kern" };
            always
                .iter()
                .filter(|((a, b), _)| (*a > 0xff || *b > 0xff) == far)
                .map(|((a, b), k)| format!("        {ty} {{ a: {a}, b: {b}, k: {k} }},\n"))
                .collect::<String>()
        };
        writeln!(
            font_items,
            "    FontData {{ px: {:.1}, ascent: {:.3}, descent: {:.3}, track: {:.3}, glyphs: &[\n{}    ], kerns: &[\n{}    ], far_kerns: &[\n{}    ] }},",
            spec.px,
            sf.ascent(),
            sf.descent(),
            track,
            glyphs,
            table(false),
            table(true)
        )
        .unwrap();
        font_names.push(spec.name);
    }
    rs.push_str("/// Pre-rendered text styles (build.rs `FONTS`).\n");
    rs.push_str("#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n#[allow(missing_docs)]\npub enum Font {\n");
    for n in &font_names {
        writeln!(rs, "    {n},").unwrap();
    }
    rs.push_str("}\n\n");
    rs.push_str("/// Font tables, in `Font` order.\npub static FONT_DATA: &[FontData] = &[\n");
    rs.push_str(&font_items);
    rs.push_str("];\n\n");

    // ------------------------------------------------------------------ language packs
    let styles = build_i18n::hash(&styles);
    rs.push_str(
        "/// Stands for the text styles and their own characters: a pack is made for one.\n",
    );
    writeln!(rs, "pub const STYLES: u32 = {styles:#010x};\n").unwrap();
    for (i, (tables, bits)) in packs.iter().enumerate() {
        let part = texts.text_part(i + 1);
        build_i18n::write_pack(&out, i + 1, styles, [&part, tables, bits]);
    }
    rs.push_str("/// The packs this build makes, in `Lang::ALL` order from the second. Not in the camera's binary.\n");
    rs.push_str("#[cfg(any(test, feature = \"sim\"))]\npub static PACKS: [&[u8]; 7] = [\n");
    for (code, _) in &LANGUAGES[1..] {
        writeln!(
            rs,
            "    include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{code}.dttlang\")),"
        )
        .unwrap();
    }
    rs.push_str("];\n\n");

    // ------------------------------------------------------------------ icons
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("assets/icons"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "svg"))
        .collect();
    files.sort();
    let mut icons: BTreeMap<String, PathBuf> = BTreeMap::new();
    for p in files {
        let stem = p.file_stem().unwrap().to_string_lossy().to_string();
        let name = stem
            .trim_end_matches("_24px")
            .trim_end_matches("_fill1")
            .to_string();
        icons.insert(name, p);
    }
    let mut enum_rs = String::new();
    let mut table = String::new();
    for (i, (name, path)) in icons.iter().enumerate() {
        writeln!(enum_rs, "    {},", camel(name)).unwrap();
        let mut sizes: Vec<u32> = SMALL.to_vec();
        if ALERT.contains(&name.as_str()) {
            sizes.push(96);
        }
        if BADGE.contains(&name.as_str()) {
            sizes = vec![BADGE_PX];
        }
        let svg = std::fs::read_to_string(path).unwrap();
        for s in sizes {
            let data = raster_icon(&svg, s, path);
            let off = blob.len();
            blob.extend_from_slice(&data);
            writeln!(
                table,
                "    IconBitmap {{ icon: {i}, size: {s}, off: {off} }},"
            )
            .unwrap();
        }
    }
    // The DTT mark, as one more icon at the boot screen's size only.
    let mark = std::fs::read_to_string(dir.join("assets/logo/dtt-logo-paths.json")).unwrap();
    writeln!(enum_rs, "    DttMark,").unwrap();
    let off = blob.len();
    blob.extend_from_slice(&raster_mark(&mark, MARK_PX));
    writeln!(
        table,
        "    IconBitmap {{ icon: {}, size: {MARK_PX}, off: {off} }},",
        icons.len()
    )
    .unwrap();
    rs.push_str("/// Material Symbols Rounded icons (assets/icons).\n");
    rs.push_str("#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n#[allow(missing_docs)]\npub enum Icon {\n");
    rs.push_str(&enum_rs);
    rs.push_str("}\n\n/// Every pre-rendered icon bitmap (square, `size`²).\npub static ICON_DATA: &[IconBitmap] = &[\n");
    rs.push_str(&table);
    rs.push_str("];\n\n");
    rs.push_str("/// All bitmaps (8-bit coverage), concatenated.\npub static BLOB: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/assets.bin\"));\n");

    std::fs::write(out.join("assets.bin"), &blob).unwrap();
    std::fs::write(out.join("assets.rs"), rs).unwrap();
}

/// `(x0, y0, w, h, coverage)`: a glyph's bitmap, top-left relative to the pen on the baseline.
type Raster = (i32, i32, u32, u32, Vec<f32>);

/// Coverage of glyph `gid` at the font's current variation.
fn raster_glyph(font: &FontRef, gid: ab_glyph::GlyphId, hs: f32, vs: f32) -> Option<Raster> {
    use ab_glyph::{OutlineCurve, point};
    let scaled = |p: ab_glyph::Point| point(p.x * hs, -p.y * vs);
    let curves: Vec<OutlineCurve> = font
        .outline(gid)?
        .curves
        .into_iter()
        .map(|c| match c {
            OutlineCurve::Line(a, b) => OutlineCurve::Line(scaled(a), scaled(b)),
            OutlineCurve::Quad(a, b, c) => OutlineCurve::Quad(scaled(a), scaled(b), scaled(c)),
            OutlineCurve::Cubic(a, b, c, d) => {
                OutlineCurve::Cubic(scaled(a), scaled(b), scaled(c), scaled(d))
            }
        })
        .collect();
    raster_curves(&curves)
}

/// Coverage of an outline in pixels, y down. The pixel box comes from the varied outline itself:
/// ab_glyph's `outline_glyph` uses the bounding box of the default instance, and a narrow
/// instance whose outline reaches outside it (Google Sans Flex `v` at wdth 88) spilled
/// coverage into the next row.
fn raster_curves(curves: &[ab_glyph::OutlineCurve]) -> Option<Raster> {
    use ab_glyph::{OutlineCurve, Point, point};
    let pts: Vec<Point> = curves
        .iter()
        .flat_map(|c| match c {
            OutlineCurve::Line(a, b) => vec![*a, *b],
            OutlineCurve::Quad(a, b, c) => vec![*a, *b, *c],
            OutlineCurve::Cubic(a, b, c, d) => vec![*a, *b, *c, *d],
        })
        .collect();
    if pts.is_empty() {
        return None;
    }
    let fold = |f: fn(f32, f32) -> f32, init: f32, y: bool| {
        pts.iter().map(|p| if y { p.y } else { p.x }).fold(init, f)
    };
    let (x0, y0) = (
        fold(f32::min, f32::MAX, false).floor(),
        fold(f32::min, f32::MAX, true).floor(),
    );
    let (x1, y1) = (
        fold(f32::max, f32::MIN, false).ceil(),
        fold(f32::max, f32::MIN, true).ceil(),
    );
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let at = |p: &Point| point(p.x - x0, p.y - y0);
    let mut r = ab_glyph_rasterizer::Rasterizer::new(w, h);
    for c in curves {
        match c {
            OutlineCurve::Line(a, b) => r.draw_line(at(a), at(b)),
            OutlineCurve::Quad(a, b, c) => r.draw_quad(at(a), at(b), at(c)),
            OutlineCurve::Cubic(a, b, c, d) => r.draw_cubic(at(a), at(b), at(c), at(d)),
        }
    }
    let mut cov = vec![0.0; w * h];
    r.for_each_pixel(|i, c| cov[i] = c);
    Some((x0 as i32, y0 as i32, w as u32, h as u32, cov))
}

/// Run-length codes a coverage bitmap row by row (runs never cross a row), with coverage cut to
/// 4 bits, the alpha depth of the ARGB4444 panel: `0x00..=0x3f` n+1 transparent pixels,
/// `0x40..=0x7f` n−0x3f solid pixels, `0x80..=0xff` n−0x7f pixels of partial coverage, packed two
/// to a byte (high nibble first, ×17 for 8 bits). Large glyphs are mostly solid or empty, so the
/// signal words and the big clock cost a fraction of their plain bitmaps (`assets::Glyph`).
fn rle_encode(buf: &[u8], w: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for row in buf.chunks(w) {
        let row: Vec<u8> = row
            .iter()
            .map(|&v| ((v as u16 * 15 + 127) / 255) as u8)
            .collect();
        let mut i = 0;
        while i < row.len() {
            let v = row[i];
            if v == 0 || v == 15 {
                let mut n = 1;
                while i + n < row.len() && row[i + n] == v && n < 64 {
                    n += 1;
                }
                out.push(if v == 0 { 0 } else { 0x40 } + (n as u8 - 1));
                i += n;
            } else {
                let mut n = 1;
                while i + n < row.len() && row[i + n] != 0 && row[i + n] != 15 && n < 128 {
                    n += 1;
                }
                out.push(0x80 + (n as u8 - 1));
                for pair in row[i..i + n].chunks(2) {
                    out.push(pair[0] << 4 | pair.get(1).copied().unwrap_or(0));
                }
                i += n;
            }
        }
    }
    out
}

fn camel(s: &str) -> String {
    s.split('_')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn attr<'a>(svg: &'a str, name: &str, path: &Path) -> &'a str {
    let key = format!(" {name}=\"");
    let i = svg
        .find(&key)
        .unwrap_or_else(|| panic!("{}: no {name}", path.display()))
        + key.len();
    let j = svg[i..].find('"').unwrap() + i;
    &svg[i..j]
}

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

fn raster_icon(svg: &str, size: u32, path: &Path) -> Vec<u8> {
    let vb: Vec<f32> = attr(svg, "viewBox", path)
        .split_whitespace()
        .map(|v| v.parse().unwrap())
        .collect();
    let p = parse_path(attr(svg, "d", path), &path.display().to_string());
    let s = size as f32 / vb[2];
    let tr = tiny_skia::Transform::from_row(s, 0.0, 0.0, s, -vb[0] * s, -vb[1] * s);
    let mut mask = tiny_skia::Mask::new(size, size).unwrap();
    mask.fill_path(&p, tiny_skia::FillRule::Winding, true, tr);
    mask.data().to_vec()
}

/// The string value of the first `"key": "..."` in `json` (the logo file is flat enough).
fn json_str<'a>(json: &'a str, key: &str) -> &'a str {
    let k = format!("\"{key}\": \"");
    let i = json.find(&k).unwrap_or_else(|| panic!("logo: no {key}")) + k.len();
    &json[i..i + json[i..].find('"').unwrap()]
}

/// The number value of the first `"key": n` in `json`.
fn json_num(json: &str, key: &str) -> f32 {
    let k = format!("\"{key}\": ");
    let i = json.find(&k).unwrap_or_else(|| panic!("logo: no {key}")) + k.len();
    let j = json[i..].find([',', '\n', '}']).unwrap() + i;
    json[i..j].trim().parse().unwrap()
}

/// The DTT mark (`assets/logo/dtt-logo-paths.json`, the M3's mark v3): the ring, filled
/// even-odd, plus the D and both Ts clipped by the clip circle, on a 100-unit square.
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
