//! The camera's texts in the user's language (README "Languages").
//!
//! The English text in the code is the key: `tr("PHOTO")`, `trf("Card {0}%", &[&62])`,
//! `trn(n, "{0} try left", "{0} tries left", &[])`. The translations, and where on the screen
//! each text goes, are in `i18n/*.txt`; build.rs turns them into tables and pre-renders just
//! the characters each style needs. A text without a translation stays English.
//!
//! Only English is in the binary as it is used. [`set`] inflates the chosen language's texts and
//! glyphs ([`crate::pack`]); if that fails the screens are in English.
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
use std::rc::Rc;
use std::sync::OnceLock;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::assets::PACKS;
use crate::pack::{Pack, Packed};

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

/// One language's texts, in the order of `KEYS`: text `i` ends at `ends[i]`, where the next one
/// starts; it is empty when there is no translation.
struct Table {
    text: String,
    ends: Vec<u16>,
}

impl Table {
    /// Inflates and checks a language's texts; `None` when anything in them is wrong.
    fn load(packed: &Packed) -> Option<Table> {
        let (ends, text) = packed.inflate()?;
        let (ends, _) = ends.as_chunks();
        let t = Table {
            text: String::from_utf8(text).ok()?,
            ends: ends.iter().map(|e| u16::from_le_bytes(*e)).collect(),
        };
        let ok = t.ends.len() == KEYS.len() && (0..KEYS.len()).all(|i| t.get(i).is_some());
        ok.then_some(t)
    }

    fn get(&self, i: usize) -> Option<&str> {
        let from = i.checked_sub(1).map_or(0, |i| self.ends[i]);
        self.text.get(from.into()..self.ends[i].into())
    }
}

/// The texts of the languages used since the start (8 to 16 KB each). They stay: a `&'static
/// str` from [`tr`] may be anywhere on the screen.
static TABLES: [OnceLock<Option<Table>>; 7] = [const { OnceLock::new() }; 7];

fn table(lang: Lang) -> Option<&'static Table> {
    let i = (lang as usize).checked_sub(1)?;
    TABLES[i].get_or_init(|| Table::load(&TEXTS[i])).as_ref()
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

    /// Its own name (Hindi's and Persian's are shaped glyphs, for the screen only).
    pub fn name(self) -> &'static str {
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

thread_local! {
    static LANG: Cell<Lang> = const { Cell::new(Lang::En) };
    static PACK: RefCell<Option<Rc<Pack>>> = const { RefCell::new(None) };
}

/// Sets the language of the texts from now on. Returns whether it is in use: when its data does
/// not inflate, the texts are English.
pub fn set(lang: Lang) -> bool {
    if lang == self::lang() {
        return true;
    }
    switch(lang, || Pack::load(&PACKS[(lang as usize).checked_sub(1)?]))
}

fn switch(lang: Lang, load: impl FnOnce() -> Option<Pack>) -> bool {
    // The old glyphs go first: the heap never holds two languages'.
    LANG.set(Lang::En);
    PACK.set(None);
    if lang == Lang::En {
        return true;
    }
    let pack = table(lang).and_then(|_| load());
    let ok = pack.is_some();
    if ok {
        PACK.set(pack.map(Rc::new));
        LANG.set(lang);
    }
    ok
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
    let t = table(lang())?;
    let i = KEYS.binary_search(&h).ok()?;
    t.get(i).filter(|s| !s.is_empty())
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
