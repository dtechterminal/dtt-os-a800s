//! The camera's texts in the user's language (README "Languages").
//!
//! The English text in the code is the key: `tr("PHOTO")`, `trf("Card {0}%", &[&62])`,
//! `trn(n, "{0} try left", "{0} tries left", &[])`. The translations, and where on the screen
//! each text goes, are in `i18n/*.txt`; build.rs turns them into one pack for each language,
//! with just the characters each style needs ([`crate::pack`]). A text without a translation
//! stays English.
//!
//! Only English is in the camera's binary. The phone sends the pack of the language the owner
//! picks, camweb keeps it in one file, and [`set`] uses that ([`keep_in`]); without it, or with a
//! damaged one, the screens are in English. The pack may be from another version than this
//! firmware: it is searched by a hash of the English text, and a text it does not have, or that
//! now shows in another place, stays English until the phone sends the newer pack.
//!
//! Hindi and Persian need shaping, which the camera cannot do: build.rs shapes their words and
//! stores each syllable or letter form that comes out as one glyph under a private-use character,
//! so a translated text is a string like any other here (numbers and names are put in at run
//! time). Persian runs right to left: strings stay in reading order and [`visual`] puts them in
//! drawing order.
//!
//! The language is per thread: the shell has one thread, and tests do not disturb each other.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fmt::{Display, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::pack::{self, Pack, Reader};

/// A language of the camera's screens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Lang {
    #[default]
    En,
    Hi,
    Es,
    Pt,
    Ru,
    Tr,
    Pl,
    Fa,
}

/// One language's texts: text `i` of `KEYS` is at `at[i]`, nowhere when the pack has none.
#[derive(Debug)]
pub struct Table {
    /// The language's own name.
    name: String,
    text: String,
    at: Vec<(u32, u16)>,
}

/// The most bytes one text of a pack may have (the longest has about 200).
const MAX_TEXT: usize = 600;

impl Table {
    /// Checks a pack's texts and finds the ones this firmware uses; `None` when anything in
    /// them is wrong.
    pub(crate) fn load(part: &[u8]) -> Option<Table> {
        let mut r = Reader(part);
        let len = r.u16()?;
        let name = r.slice(len.into())?;
        let n = usize::from(r.u16()?);
        let list = r.slice(n * 8)?;
        let text = std::str::from_utf8(r.0).ok()?;
        let mut t = Table {
            name: std::str::from_utf8(name).ok()?.into(),
            text: String::new(),
            at: vec![(0, 0); KEYS.len()],
        };
        let shown = |s: &str| s.len() <= MAX_TEXT && !s.contains(char::is_control);
        if t.name.is_empty() || !shown(&t.name) {
            return None;
        }
        let mut from = 0;
        for e in list.as_chunks::<8>().0 {
            let key = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
            let check = u16::from_le_bytes([e[4], e[5]]);
            let len = u16::from_le_bytes([e[6], e[7]]);
            let s = text.get(from..from + usize::from(len))?;
            from += s.len();
            if !shown(s) {
                return None;
            }
            if let Ok(i) = KEYS.binary_search(&key)
                && CHECKS[i] == check
            {
                t.at[i] = (t.text.len() as u32, len);
                t.text.push_str(s);
            }
        }
        t.text.shrink_to_fit();
        (from == text.len()).then_some(t)
    }

    /// How many of this firmware's texts it does not have.
    fn missing(&self) -> usize {
        self.at.iter().filter(|a| a.1 == 0).count()
    }

    fn get(&self, i: usize) -> Option<&str> {
        let (from, len) = (self.at[i].0 as usize, usize::from(self.at[i].1));
        self.text.get(from..from + len).filter(|s| !s.is_empty())
    }
}

/// How much room a text has at a place on the screen, and the styles to try there, the wanted
/// one first (`place` lines in `i18n/*.txt`).
#[derive(Clone, Copy, Debug)]
pub struct Place {
    /// Pixels.
    pub room: i32,
    /// Lines.
    pub lines: usize,
    /// Styles.
    pub fonts: &'static [crate::assets::Font],
}

include!(concat!(env!("OUT_DIR"), "/texts.rs"));

impl Lang {
    /// Every language, in the order the camera cycles them.
    pub const ALL: [Lang; 8] = [
        Lang::En,
        Lang::Hi,
        Lang::Es,
        Lang::Pt,
        Lang::Ru,
        Lang::Tr,
        Lang::Pl,
        Lang::Fa,
    ];

    /// Its code in `/data/shell.json`, on the shell socket and in the API.
    pub fn code(self) -> &'static str {
        CODES[self as usize]
    }

    /// Its English name.
    pub fn name(self) -> &'static str {
        const NAMES: [&str; 8] = [
            "English",
            "Hindi",
            "Spanish",
            "Portuguese",
            "Russian",
            "Turkish",
            "Polish",
            "Persian",
        ];
        NAMES[self as usize]
    }

    /// The language with this code.
    pub fn from_code(code: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.code() == code)
    }
}

impl Serialize for Lang {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.code())
    }
}

/// English for anything unknown, so a settings file of a later version keeps its other settings.
impl<'de> Deserialize<'de> for Lang {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Lang, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(v.as_str().and_then(Lang::from_code).unwrap_or_default())
    }
}

/// The pack that is there to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    /// Its language.
    pub lang: Lang,
    /// Its checksum.
    pub id: u32,
    /// How many of this firmware's texts it does not have: with any, a newer one is wanted.
    pub missing: usize,
}

/// Where packs come from.
enum Source {
    /// The camera: the one file camweb keeps.
    File(PathBuf),
    /// Tests and the simulator: all of this build's.
    #[cfg(any(test, feature = "sim"))]
    Build,
    /// None (English only).
    #[cfg(not(any(test, feature = "sim")))]
    Nowhere,
}

#[cfg(any(test, feature = "sim"))]
const START: Source = Source::Build;
#[cfg(not(any(test, feature = "sim")))]
const START: Source = Source::Nowhere;

/// Why [`reload`] offers nothing when no phone sent a pack.
pub const NO_FILE: &str = "no file";

/// The most different packs whose texts are kept, as they are never freed ([`TABLES`]).
const MAX_TABLES: usize = 32;

thread_local! {
    static SOURCE: RefCell<Source> = const { RefCell::new(START) };
    static OFFER: Cell<Option<Offer>> = const { Cell::new(None) };
    static LANG: Cell<Lang> = const { Cell::new(Lang::En) };
    static TEXTS: Cell<Option<&'static Table>> = const { Cell::new(None) };
    static PACK: RefCell<Option<Rc<Pack>>> = const { RefCell::new(None) };
    /// The texts of the packs used since the start, by checksum (15 to 35 KB each). They stay:
    /// a `&'static str` from [`tr`] may be anywhere on the screen.
    static TABLES: RefCell<Vec<(u32, &'static Table)>> = const { RefCell::new(Vec::new()) };
}

/// Takes packs from the file `path` from now on; [`reload`] reads it.
pub fn keep_in(path: &Path) {
    SOURCE.set(Source::File(path.into()));
    OFFER.set(None);
}

/// The pack file: the one there is, or this build's for `lang`.
fn file(lang: Lang) -> Option<Cow<'static, [u8]>> {
    SOURCE.with_borrow(|s| match s {
        Source::File(p) => crate::startpic::read_regular(p, pack::MAX_FILE).map(Cow::Owned),
        #[cfg(any(test, feature = "sim"))]
        Source::Build => {
            let i = (lang as usize).checked_sub(1)?;
            Some(Cow::Borrowed(crate::assets::PACKS[i]))
        }
        #[cfg(not(any(test, feature = "sim")))]
        Source::Nowhere => {
            let _ = lang;
            None
        }
    })
}

/// Reads the pack file again, after camweb wrote it and at the start: what it offers, or why
/// nothing. `lang`, the language of the settings, is put to use if the file is for it.
pub fn reload(lang: Lang) -> Result<Offer, &'static str> {
    OFFER.set(None);
    let (header, table, glyphs) = pack::open(&file(lang).ok_or(NO_FILE)?)?;
    OFFER.set(Some(Offer {
        lang: header.lang,
        id: header.id,
        missing: table.missing(),
    }));
    if header.lang == lang {
        // The old glyphs go first: the heap should not hold them twice for long.
        set(Lang::En);
        use_pack(header, table, glyphs);
    }
    OFFER.get().ok_or("no pack")
}

/// The pack that is there, if any.
pub fn offer() -> Option<Offer> {
    OFFER.get()
}

/// Whether [`set`] can be expected to work.
pub fn has(lang: Lang) -> bool {
    SOURCE.with_borrow(|s| match s {
        #[cfg(any(test, feature = "sim"))]
        Source::Build => true,
        _ => lang == Lang::En || OFFER.get().is_some_and(|o| o.lang == lang),
    })
}

/// Sets the language of the texts from now on. Returns whether it is in use: without a good pack
/// for it the texts are English.
pub fn set(lang: Lang) -> bool {
    if lang == self::lang() {
        return true;
    }
    // The old glyphs go first: the heap never holds two languages'.
    LANG.set(Lang::En);
    TEXTS.set(None);
    PACK.set(None);
    if lang == Lang::En {
        return true;
    }
    let Some(Ok((header, table, glyphs))) = file(lang).map(|f| pack::open(&f)) else {
        return false;
    };
    header.lang == lang && use_pack(header, table, glyphs)
}

fn use_pack(header: pack::Header, table: Table, glyphs: Pack) -> bool {
    let offer = Offer {
        lang: header.lang,
        id: header.id,
        missing: table.missing(),
    };
    let kept = TABLES.with_borrow_mut(|all| {
        if let Some((_, t)) = all.iter().find(|t| t.0 == header.id) {
            return Some(*t);
        }
        (all.len() < MAX_TABLES).then(|| {
            let t: &'static Table = Box::leak(Box::new(table));
            all.push((header.id, t));
            t
        })
    });
    if kept.is_none() {
        return false;
    }
    OFFER.set(Some(offer));
    TEXTS.set(kept);
    PACK.set(Some(Rc::new(glyphs)));
    LANG.set(header.lang);
    true
}

/// The language's own name while it is in use (Hindi's and Persian's are shaped glyphs, for the
/// screen only), else its English one, which can be written in every language.
pub fn name(lang: Lang) -> &'static str {
    TEXTS
        .get()
        .filter(|_| lang == self::lang())
        .map_or(lang.name(), |t| &t.name)
}

/// The glyphs of the language in use (`None` for English).
pub fn pack() -> Option<Rc<Pack>> {
    PACK.with_borrow(Clone::clone)
}

/// The language of the texts.
pub fn lang() -> Lang {
    LANG.get()
}

/// Whether the texts run right to left (then lines sit at the right edge of their place).
pub fn rtl() -> bool {
    lang() == Lang::Fa
}

/// FNV-1a: the tables hold hashes of the keys, not the keys (build.rs checks they differ).
fn hash(parts: &[&str]) -> u32 {
    parts
        .iter()
        .flat_map(|p| p.bytes())
        .fold(0x811c_9dc5, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        })
}

fn lookup(h: u32) -> Option<&'static str> {
    TEXTS.get()?.get(KEYS.binary_search(&h).ok()?)
}

/// `text` in the user's language. Where one English word needs two translations, the key says
/// which after an `@` (`STOP@lap`); the screen never shows that part.
pub fn tr(text: &'static str) -> &'static str {
    lookup(hash(&[text])).unwrap_or_else(|| match text.split_once('@') {
        Some((t, _)) => t,
        None => text,
    })
}

/// Marks a text that something else hands to [`tr`] later (a constant, a table).
pub const fn tx(text: &'static str) -> &'static str {
    text
}

/// [`tr`] with `{0}`, `{1}` … replaced by `args`.
pub fn trf(text: &'static str, args: &[&dyn Display]) -> String {
    fill(tr(text), args)
}

/// The form of a text for `n`: `{0}` is `n`, `{1}` … are `args`.
pub fn trn(
    n: impl Into<u64>,
    one: &'static str,
    other: &'static str,
    args: &[&dyn Display],
) -> String {
    let n = n.into();
    let form = match lookup(hash(&[one, "||", other])) {
        Some(t) => {
            let forms = t.split("||");
            let last = forms.clone().count() - 1;
            forms.clone().nth(plural(lang(), n).min(last)).unwrap_or(t)
        }
        None if n == 1 => one,
        None => other,
    };
    let mut all: Vec<&dyn Display> = vec![&n];
    all.extend(args);
    fill(form, &all)
}

/// Which form of a translation `n` takes (CLDR, whole numbers; as the app's `pluralForm`).
/// es, tr, en: one, other. hi, pt, fa: 0 and 1 are one. ru, pl: one, few, many.
fn plural(lang: Lang, n: u64) -> usize {
    let few = (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100));
    match lang {
        Lang::Ru if n % 10 == 1 && n % 100 != 11 => 0,
        Lang::Pl if n == 1 => 0,
        Lang::Ru | Lang::Pl => 2 - usize::from(few),
        Lang::Hi | Lang::Pt | Lang::Fa => usize::from(n > 1),
        _ => usize::from(n != 1),
    }
}

fn fill(text: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let b = rest.as_bytes();
        let arg = b
            .get(i + 1)
            .filter(|_| b.get(i + 2) == Some(&b'}'))
            .and_then(|d| args.get(usize::from(d.wrapping_sub(b'0'))));
        match arg {
            Some(a) => {
                let _ = write!(out, "{a}");
                rest = &rest[i + 3..];
            }
            None => {
                out.push('{');
                rest = &rest[i + 1..];
            }
        }
    }
    out + rest
}

/// A number with `digits` decimals, with a comma where the language writes one.
pub fn dec(v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$}");
    match lang() {
        Lang::En | Lang::Hi | Lang::Fa => s,
        _ => s.replace('.', ","),
    }
}

/// The short name of month 1 to 12 in capitals, as the start check shows a date (`17 DEC`).
pub fn month(m: usize) -> &'static str {
    const MONTHS: [&str; 12] = [
        tx("JAN"),
        tx("FEB"),
        tx("MAR"),
        tx("APR"),
        tx("MAY"),
        tx("JUN"),
        tx("JUL"),
        tx("AUG"),
        tx("SEP"),
        tx("OCT"),
        tx("NOV"),
        tx("DEC"),
    ];
    m.checked_sub(1)
        .and_then(|i| MONTHS.get(i))
        .map_or("?", |t| tr(t))
}

// ------------------------------------------------------------------ shaped words

/// Private-use characters that stand for the parts of shaped words (build.rs): Hindi's.
const HI_WORDS: std::ops::RangeInclusive<char> = '\u{e000}'..='\u{ebff}';
/// Persian's.
const FA_WORDS: std::ops::RangeInclusive<char> = '\u{ec00}'..='\u{f8ff}';

/// A part of a shaped word. Nothing from outside the shell may hold one (`dots::sanitize`): a phone could
/// otherwise put the camera's own words into its name.
pub fn is_word(c: char) -> bool {
    HI_WORDS.contains(&c) || FA_WORDS.contains(&c)
}

/// The other one of a pair of brackets: `«` opens a quotation in both directions.
fn mirror(c: char) -> char {
    match c {
        '«' => '»',
        '»' => '«',
        '(' => ')',
        ')' => '(',
        c => c,
    }
}

fn is_rtl(c: char) -> bool {
    FA_WORDS.contains(&c)
}

/// `s` in drawing order, left to right. Only a text with Persian words changes: its pieces run
/// from right to left, except numbers and Latin words, which keep their own order. This is the
/// part of the Unicode bidirectional algorithm these texts need (the letters are shaped
/// already), with a number and its Latin unit kept together (`48.6 GB`).
pub fn visual(s: &str) -> Cow<'_, str> {
    if !s.contains(is_rtl) {
        return Cow::Borrowed(s);
    }
    // Pieces in reading order: a Persian letter, a run of text without spaces, or a separator.
    #[derive(Clone, Copy, PartialEq)]
    enum Dir {
        Rtl,
        Ltr,
        Between,
    }
    let mut pieces: Vec<(&str, Dir)> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap_or(' ');
        let end = |f: &dyn Fn(char) -> bool| s[i..].find(f).map_or(s.len(), |n| i + n);
        let (end, dir) = if is_rtl(c) {
            (i + c.len_utf8(), Dir::Rtl)
        } else if c == ' ' {
            (end(&|c| c != ' '), Dir::Between)
        } else {
            let e = end(&|c| c == ' ' || is_rtl(c));
            // Punctuation at the end of a word or number belongs to the line.
            let word = s[i..e].trim_end_matches(['.', ',', ':', '!', '?', '…', '·', '»', ')']);
            if word.contains(char::is_alphanumeric) {
                (i + word.len(), Dir::Ltr)
            } else {
                (e, Dir::Between)
            }
        };
        pieces.push((&s[i..end], dir));
        i = end;
    }
    let splits = |p: &(&str, Dir)| p.0.contains(['·', ':', '›', '‹']);
    // Right to left, each left-to-right phrase whole: `48.6 GB`, `482 913`, `Pixel 8 Pro`.
    let mut out = String::with_capacity(s.len());
    let mut end = pieces.len();
    while end > 0 {
        let mut start = end - 1;
        if pieces[start].1 == Dir::Ltr {
            while let Some(j) = pieces[..start].iter().rposition(|p| p.1 != Dir::Between)
                && pieces[j].1 == Dir::Ltr
                && !pieces[j + 1..start].iter().any(splits)
            {
                start = j;
            }
        }
        if start + 1 < end || pieces[start].1 != Dir::Between {
            pieces[start..end].iter().for_each(|p| out.push_str(p.0));
        } else {
            out.extend(pieces[start].0.chars().rev().map(mirror));
        }
        end = start;
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests;
