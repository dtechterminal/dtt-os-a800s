// The translated texts (part of build.rs, README "Languages"): reads `i18n/*.txt`, writes the
// tables `src/i18n.rs` includes (`$OUT_DIR/texts.rs`) and each language's pack
// (`$OUT_DIR/<code>.dttlang`), and says which characters every text style needs for each language.
//
// Hindi and Persian are shaped here, word by word: every syllable or letter form that comes out
// gets one character of the private-use area, and one glyph per style it shows in. Their widths
// are whole pixels, so the strokes that join two of them meet at a pixel's edge. Cyrillic letters come from Roboto Flex at
// the same weight, width and optical size (Google Sans Flex has none), Hindi from Noto Sans
// Devanagari, Persian from Vazirmatn.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use ab_glyph::{Font as _, FontRef, OutlineCurve, Point, VariableFont as _, point};

#[path = "i18n/parse.rs"]
pub mod parse;
use parse::{LANGUAGES, Texts};

/// The first private-use character of Hindi's and Persian's words (`src/i18n.rs`).
const HI_WORDS: u32 = 0xe000;
const FA_WORDS: u32 = 0xec00;
const END_WORDS: u32 = 0xf900;

/// Styles that show names from outside the camera (phones, networks; `views::name` and the
/// sanitised texts): every pack has whole alphabets for them, not just the texts' letters: the
/// Latin ones, and the Russian one in Russian.
const NAME_STYLES: &[&str] = &["Lead40", "Line26", "Line23"];
/// Polish and Turkish letters outside Latin-1.
const LATIN_EXT: &str = "ĄąĆćĘęĞğİıŁłŃńŚśŞşŹźŻż";
/// The style of a language's own name in the menu.
const LANGUAGE_STYLE: &str = "Line23";

/// One instance of the typefaces: size in pixels, axes, and tabular digits.
#[derive(Clone, Copy)]
pub struct Style {
    pub name: &'static str,
    pub px: f32,
    pub wght: f32,
    pub wdth: f32,
    /// Letter spacing in pixels.
    pub track: f32,
    pub tnum: bool,
}

/// The typefaces, by the script they are for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Script {
    Latin,
    Cyrillic,
    Hindi,
    Persian,
}

fn script(c: char) -> Script {
    match c as u32 {
        0x400..=0x4ff => Script::Cyrillic,
        0x900..=0x97f => Script::Hindi,
        0x600..=0x6ff | 0x200c | 0x200d => Script::Persian,
        _ => Script::Latin,
    }
}

/// A character or word shaped at one size: its advance, and its outline around the pen (pixels, y down).
type Shaped = (f32, Vec<OutlineCurve>);

/// What a character stands for: itself, or a part (rustybuzz cluster) of a shaped word.
type Source = (String, Option<u32>);

/// What such a part looks like: its glyphs and where they sit, at one instance of the typeface.
type Look = Vec<(u32, i32, i32, i32)>;

/// The glyphs of `s` in drawing order.
fn glyphs(
    face: &rustybuzz::Face,
    features: &[rustybuzz::Feature],
    s: &str,
) -> Vec<(rustybuzz::GlyphInfo, rustybuzz::GlyphPosition)> {
    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str(s);
    buf.guess_segment_properties();
    let out = rustybuzz::shape(face, features, buf);
    let infos = out.glyph_infos().iter().copied();
    infos.zip(out.glyph_positions().iter().copied()).collect()
}

pub struct Built {
    texts: Texts,
    styles: Vec<Style>,
    files: [Vec<u8>; 4],
    /// The parts of Hindi (true) and Persian words by what they look like, and an example of each.
    parts: BTreeMap<(bool, Look), char>,
    sources: BTreeMap<char, Source>,
    /// Per language (its index in `LANGUAGES`) and style: the characters its texts need, and the
    /// pairs that stand beside each other. English's are there in every language.
    need: BTreeMap<(usize, &'static str), BTreeSet<char>>,
    pairs: BTreeMap<(usize, &'static str), BTreeSet<(char, char)>>,
    advances: HashMap<(&'static str, Source), f32>,
}

/// Writes language `lang`'s pack into `out` (format: `src/pack.rs`): its texts, its glyph tables
/// and its bitmaps, for the text styles `styles` stands for.
pub fn write_pack(out: &Path, lang: usize, styles: u32, parts: [&[u8]; 3]) {
    use std::io::Write as _;
    let code = LANGUAGES[lang].0;
    let mut f = b"DTTLNG01".to_vec();
    f.extend(code.as_bytes());
    f.resize(12, 0);
    f.extend(styles.to_le_bytes());
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    for p in parts {
        f.extend(u32::try_from(p.len()).unwrap().to_le_bytes());
        z.write_all(p).unwrap();
    }
    let z = z.finish().unwrap();
    let mut crc = flate2::Crc::new();
    crc.update(&f);
    crc.update(&z);
    f.extend(crc.sum().to_le_bytes());
    f.extend(z);
    std::fs::write(out.join(format!("{code}.dttlang")), f).unwrap();
}

/// FNV-1a, as `src/i18n.rs` has it.
pub fn hash(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

fn is_word(c: char) -> bool {
    (HI_WORDS..END_WORDS).contains(&(c as u32))
}

impl Built {
    /// Reads the texts of the crate in `dir` and works out what each of `styles` needs.
    pub fn new(dir: &Path, styles: Vec<Style>) -> Built {
        println!("cargo:rerun-if-changed=i18n");
        println!("cargo:rerun-if-changed=build_i18n.rs");
        let mut texts = Texts::default();
        let mut files: Vec<_> = std::fs::read_dir(dir.join("i18n"))
            .expect("i18n")
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "txt"))
            .collect();
        files.sort();
        for p in files {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let src = std::fs::read_to_string(&p).unwrap();
            parse::parse(&name, &src, &mut texts).unwrap_or_else(|e| panic!("i18n/{e}"));
        }
        let font = |f: &str| std::fs::read(dir.join("assets/fonts").join(f)).expect(f);
        let mut b = Built {
            texts,
            styles,
            files: [
                font("GoogleSansFlex-dtt.ttf"),
                font("RobotoFlex-cyrillic.ttf"),
                font("NotoSansDevanagari-dtt.ttf"),
                font("Vazirmatn-dtt.ttf"),
            ],
            parts: BTreeMap::new(),
            sources: BTreeMap::new(),
            need: BTreeMap::new(),
            pairs: BTreeMap::new(),
            advances: HashMap::new(),
        };
        b.plan();
        b
    }

    fn style(&self, name: &str) -> Style {
        *self
            .styles
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("i18n: no style {name}"))
    }

    /// Replaces the Hindi and Persian words of `s` by their characters.
    fn encode(&mut self, s: &str) -> String {
        let mut out = String::new();
        let mut word = String::new();
        for c in s.chars().chain(['\0']) {
            if matches!(script(c), Script::Hindi | Script::Persian) {
                word.push(c);
                continue;
            }
            if !word.is_empty() {
                let w = std::mem::take(&mut word);
                out += &self.word(w);
            }
            if c != '\0' {
                out.push(c);
            }
        }
        out
    }

    /// The characters of a Hindi or Persian word: one for each of its letters or syllables, as
    /// they look at their place in it. Two that look the same are one character.
    fn word(&mut self, w: String) -> String {
        let any = Style {
            name: "",
            px: 100.0,
            wght: 500.0,
            wdth: 100.0,
            track: 0.0,
            tnum: false,
        };
        let looks: BTreeMap<u32, Look> = self.with_face(&any, &w, |font, hb, features| {
            let mut looks: BTreeMap<u32, Look> = BTreeMap::new();
            for (g, p) in glyphs(hb, &features, &w) {
                let empty = font.outline(ab_glyph::GlyphId(g.glyph_id as u16)).is_none();
                if !(empty && p.x_advance == 0) {
                    let at = (g.glyph_id, p.x_advance, p.x_offset, p.y_offset);
                    looks.entry(g.cluster).or_default().push(at);
                }
            }
            looks
        });
        let hindi = script(w.chars().next().unwrap()) == Script::Hindi;
        let (from, to) = match hindi {
            true => (HI_WORDS, FA_WORDS),
            false => (FA_WORDS, END_WORDS),
        };
        let mut out = String::new();
        for (cluster, look) in looks {
            let next = from + self.parts.keys().filter(|k| k.0 == hindi).count() as u32;
            let c = *self.parts.entry((hindi, look)).or_insert_with(|| {
                assert!(next < to, "i18n: too many different letters");
                let c = char::from_u32(next).unwrap();
                self.sources.insert(c, (w.clone(), Some(cluster)));
                c
            });
            out.push(c);
        }
        out
    }

    /// Picks the style every text gets in every language, as `dots::fitted` will on the camera,
    /// and notes the characters that style needs.
    fn plan(&mut self) {
        let texts = self.texts.clone();
        let mut seen: Vec<(usize, &parse::Place, String, bool)> = Vec::new();
        for (lang, (code, _)) in LANGUAGES.iter().enumerate() {
            for t in &texts.texts {
                if lang > 0 && t.to[lang - 1].is_none() {
                    println!("cargo:warning=i18n/{}: no {code} for {:?}", t.at, t.key);
                }
                // Any number may stand where an example has one.
                let mut args = t.places.iter().flat_map(|p| &p.1);
                let digits = args.any(|a| a.contains(|c: char| c.is_ascii_digit() || c == '~'));
                for (place, s) in texts.shown(t, lang, &mut |s| self.encode(s)) {
                    seen.push((lang, place, s, digits));
                }
            }
        }
        for (lang, place, s, digits) in seen {
            let fits = place
                .fonts
                .iter()
                .find(|f| place.lines > 1 || self.width(f, &s).round() as i32 <= place.room);
            let last = place.fonts.last().expect("a style");
            let style = self.style(fits.unwrap_or(last)).name;
            let need = self.need.entry((lang, style)).or_default();
            need.extend(s.chars());
            if digits {
                need.extend('0'..='9');
            }
            let pairs = self.pairs.entry((lang, style)).or_default();
            pairs.extend(s.chars().zip(s.chars().skip(1)));
        }
        let ru = LANGUAGES.iter().position(|l| l.0 == "ru").expect("ru");
        let mut names: BTreeSet<char> = LATIN_EXT.chars().collect();
        names.extend(('À'..='ÿ').filter(|c| c.is_alphabetic()));
        for s in NAME_STYLES {
            let style = self.style(s).name;
            for lang in 1..LANGUAGES.len() {
                self.need.entry((lang, style)).or_default().extend(&names);
            }
            let cyrillic = self.need.entry((ru, style)).or_default();
            cyrillic.extend(('А'..='я').chain("Ёё".chars()));
        }
        let style = self.style(LANGUAGE_STYLE).name;
        for (lang, (_, name)) in LANGUAGES.iter().enumerate().skip(1) {
            let n = self.encode(name);
            let need = self.need.entry((lang, style)).or_default();
            need.extend(n.chars());
            let pairs = self.pairs.entry((lang, style)).or_default();
            pairs.extend(n.chars().zip(n.chars().skip(1)));
        }
    }

    /// The characters style `name` needs for language `lang`.
    pub fn needs(&self, lang: usize, name: &'static str) -> BTreeSet<char> {
        self.need.get(&(lang, name)).cloned().unwrap_or_default()
    }

    /// What character `c` stands for in the font.
    pub fn source(&self, c: char) -> Source {
        let part = self.sources.get(&c).cloned();
        part.unwrap_or_else(|| (c.to_string(), None))
    }

    /// `f` with the typeface for `s` set to `style`.
    fn with_face<R>(
        &self,
        style: &Style,
        s: &str,
        f: impl FnOnce(&FontRef, &rustybuzz::Face, Vec<rustybuzz::Feature>) -> R,
    ) -> R {
        let of = script(s.chars().next().unwrap_or(' '));
        let bytes = &self.files[of as usize];
        let mut font = FontRef::try_from_slice(bytes).expect("font parse");
        let mut hb = rustybuzz::Face::from_slice(bytes, 0).expect("font parse (rustybuzz)");
        let opsz = style.px.clamp(8.0, 144.0);
        let axes: Vec<([u8; 4], f32)> = match of {
            // The signal words: Roboto Flex's black is heavier and set tighter than Google Sans
            // Flex's, and its letters run together at the same values.
            Script::Cyrillic if style.wght >= 800.0 => vec![
                (*b"wght", style.wght - 100.0),
                (*b"wdth", style.wdth),
                (*b"opsz", opsz.min(40.0)),
            ],
            Script::Latin | Script::Cyrillic => vec![
                (*b"wght", style.wght),
                (*b"wdth", style.wdth),
                (*b"opsz", opsz),
            ],
            Script::Hindi => vec![
                (*b"wght", style.wght.min(900.0)),
                (*b"wdth", style.wdth.clamp(62.5, 100.0)),
            ],
            Script::Persian => vec![(*b"wght", style.wght.min(900.0))],
        };
        for (tag, v) in &axes {
            assert!(font.set_variation(tag, *v), "{of:?}: no axis");
        }
        let vars: Vec<_> = axes
            .iter()
            .map(|(tag, value)| rustybuzz::Variation {
                tag: rustybuzz::ttf_parser::Tag::from_bytes(tag),
                value: *value,
            })
            .collect();
        hb.set_variations(&vars);
        let set = |tag, on| {
            let tag = rustybuzz::ttf_parser::Tag::from_bytes(tag);
            vec![rustybuzz::Feature::new(tag, on, ..)]
        };
        let features = match of {
            Script::Latin if style.tnum && s != " " => set(b"tnum", 1),
            // A letter keeps one width whatever stands beside it.
            Script::Hindi | Script::Persian => set(b"kern", 0),
            _ => Vec::new(),
        };
        f(&font, &hb, features)
    }

    /// Shapes `s` (one character, a pair, or a part of a word) in style `name`.
    pub fn shape(&self, name: &str, (s, part): &Source) -> Shaped {
        let style = self.style(name);
        self.with_face(&style, s, |font, hb, features| {
            let mut glyphs = glyphs(hb, &features, s);
            glyphs.retain(|(g, _)| part.is_none_or(|p| p == g.cluster));
            // Beside capitals and in the smallest lines Hindi and Persian need more size to read
            // as well; the signal words' tails would reach into the line below them.
            let tall = match script(s.chars().next().unwrap()) {
                Script::Hindi | Script::Persian if style.track > 0.0 || style.px <= 20.0 => 1.14,
                Script::Hindi if style.px >= 80.0 => 0.86,
                Script::Persian if style.px >= 80.0 => 0.78,
                _ => 1.0,
            };
            let k = style.px / hb.units_per_em() as f32 * tall;
            // A part of a word is as wide as whole pixels.
            let width = k * glyphs.iter().map(|g| g.1.x_advance as f32).sum::<f32>();
            let (whole, kx) = match part {
                Some(_) if width > 0.0 => {
                    let whole = width.round().max(1.0);
                    (whole, k * whole / width)
                }
                _ => (width, k),
            };
            let mut pen = (0.0, 0.0);
            let mut curves = Vec::new();
            for (g, p) in &glyphs {
                assert!(g.glyph_id != 0 || s == " ", "{name}: no glyph for {s:?}");
                let x = pen.0 + p.x_offset as f32;
                let y = pen.1 + p.y_offset as f32;
                let at = |q: Point| point((q.x + x) * kx, -(q.y + y) * k);
                let gid = ab_glyph::GlyphId(g.glyph_id as u16);
                for c in font.outline(gid).into_iter().flat_map(|o| o.curves) {
                    curves.push(match c {
                        OutlineCurve::Line(a, b) => OutlineCurve::Line(at(a), at(b)),
                        OutlineCurve::Quad(a, b, c) => OutlineCurve::Quad(at(a), at(b), at(c)),
                        OutlineCurve::Cubic(a, b, c, d) => {
                            OutlineCurve::Cubic(at(a), at(b), at(c), at(d))
                        }
                    });
                }
                pen.0 += p.x_advance as f32;
                pen.1 += p.y_advance as f32;
            }
            (whole, curves)
        })
    }

    fn advance(&mut self, name: &'static str, s: Source) -> f32 {
        if let Some(a) = self.advances.get(&(name, s.clone())) {
            return *a;
        }
        let a = self.shape(name, &s).0;
        self.advances.insert((name, s), a);
        a
    }

    /// The kerning between two characters of one typeface, if it is worth keeping.
    fn kern(&mut self, name: &'static str, a: char, b: char) -> f32 {
        if a == ' ' || b == ' ' || is_word(a) || is_word(b) || script(a) != script(b) {
            return 0.0;
        }
        let k = self.advance(name, (format!("{a}{b}"), None))
            - self.advance(name, (a.to_string(), None))
            - self.advance(name, (b.to_string(), None));
        if k.abs() < 0.5 { 0.0 } else { k }
    }

    /// The width `text::measure` will give.
    fn width(&mut self, name: &str, s: &str) -> f32 {
        let style = self.style(name);
        let mut x = 0.0;
        let mut prev = None;
        for c in s.chars() {
            if let Some(p) = prev {
                x += self.kern(style.name, p, c);
            }
            let source = self.source(c);
            x += self.advance(style.name, source);
            x += if is_word(c) { 0.0 } else { style.track };
            prev = Some(c);
        }
        x
    }

    /// Kerning of the pairs language `lang`'s texts have in style `name`, beyond printable ASCII
    /// and `°` `·` (build.rs has those).
    pub fn kerns(&mut self, lang: usize, name: &str) -> Vec<(char, char, f32)> {
        let name = self.style(name).name;
        let near = |c: char| c.is_ascii() || matches!(c, '°' | '·');
        let pairs = self.pairs.get(&(lang, name)).cloned().unwrap_or_default();
        pairs
            .into_iter()
            .filter(|(a, b)| !(near(*a) && near(*b)))
            .map(|(a, b)| (a, b, self.kern(name, a, b)))
            .filter(|k| k.2 != 0.0)
            .collect()
    }

    /// The texts by the hash of their key, each with a check of where it shows: a pack made when
    /// the text had other places (so other styles, or less room) does not fit it any more.
    fn keys(&self) -> BTreeMap<u32, (u16, usize)> {
        let mut keys: BTreeMap<u32, (u16, usize)> = BTreeMap::new();
        for (i, t) in self.texts.texts.iter().enumerate() {
            let mut at = String::new();
            for (name, args) in &t.places {
                let p = self.texts.place(name).expect("a place");
                write!(at, "{} {} {:?} {args:?};", p.room, p.lines, p.fonts).unwrap();
            }
            if let Some((_, o)) = keys.insert(hash(&t.key), (hash(&at) as u16, i)) {
                let o = &self.texts.texts[o].key;
                panic!("i18n: {:?} and {o:?} have the same hash; reword one", t.key);
            }
        }
        keys
    }

    /// The texts of language `lang` as its pack has them (`src/i18n.rs` `Table::load` reads it):
    /// its own name, then how many texts, each one's key, check and length, and the texts.
    pub fn text_part(&mut self, lang: usize) -> Vec<u8> {
        let name = self.encode(LANGUAGES[lang].1);
        let mut out = (name.len() as u16).to_le_bytes().to_vec();
        out.extend(name.as_bytes());
        let mut list = Vec::new();
        for (key, (check, i)) in self.keys() {
            if let Some(s) = self.texts.texts[i].to[lang - 1].clone() {
                list.push((key, check, self.encode(&s)));
            }
        }
        out.extend(u16::try_from(list.len()).unwrap().to_le_bytes());
        for (key, check, s) in &list {
            out.extend(key.to_le_bytes());
            out.extend(check.to_le_bytes());
            out.extend(u16::try_from(s.len()).unwrap().to_le_bytes());
        }
        out.extend(list.iter().flat_map(|t| t.2.bytes()));
        out
    }

    /// `$OUT_DIR/texts.rs`: what `src/i18n.rs` includes.
    pub fn tables(&self) -> String {
        let keys = self.keys();
        let mut rs = String::from("// Generated by build.rs. Do not edit.\n\n");
        let hashes: Vec<&u32> = keys.keys().collect();
        let checks: Vec<u16> = keys.values().map(|k| k.0).collect();
        let n = keys.len();
        writeln!(rs, "static KEYS: [u32; {n}] = {hashes:?};").unwrap();
        writeln!(rs, "static CHECKS: [u16; {n}] = {checks:?};").unwrap();
        let codes: Vec<&str> = LANGUAGES.iter().map(|l| l.0).collect();
        writeln!(rs, "static CODES: [&str; 8] = {codes:?};").unwrap();
        rs.push_str("\n/// The places of the texts (`i18n/places.txt`).\n#[allow(missing_docs)]\n");
        rs.push_str("pub mod places {\n    use super::Place;\n    use crate::assets::Font;\n");
        for p in &self.texts.places {
            let fonts: Vec<String> = p.fonts.iter().map(|f| format!("Font::{f}")).collect();
            writeln!(
                rs,
                "    pub const {}: Place = Place {{ room: {}, lines: {}, fonts: &[{}] }};",
                p.name.to_uppercase(),
                p.room,
                p.lines,
                fonts.join(", ")
            )
            .unwrap();
        }
        rs.push_str("    #[cfg(test)]\n    pub const ALL: &[(&str, Place)] = &[\n");
        for p in &self.texts.places {
            writeln!(rs, "        ({:?}, {}),", p.name, p.name.to_uppercase()).unwrap();
        }
        rs.push_str("    ];\n}\n");
        rs
    }
}
