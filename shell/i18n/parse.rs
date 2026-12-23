// The camera's texts as written in `i18n/*.txt`. Shared by build.rs (which turns them into tables
// and glyphs) and the tests of `src/i18n.rs` (which check them).

/// The languages of the camera's screens, English first: code and own name. The order is the one
/// the camera's menu cycles and the app's picker shows (app i18n/Tr.kt `LANGUAGES`).
pub const LANGUAGES: [(&str, &str); 8] = [
    ("en", "English"),
    ("hi", "हिन्दी"),
    ("es", "Español"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("tr", "Türkçe"),
    ("pl", "Polski"),
    ("fa", "فارسی"),
];

/// Between the plural forms of a text and of its translations.
pub const FORMS: &str = "||";

/// A place on a screen: how wide a text may be there, how many lines it may take, and the
/// styles to try, the wanted one first.
#[derive(Debug, Clone)]
pub struct Place {
    /// Its name in the texts and in `i18n::places` (upper case).
    pub name: String,
    /// Pixels.
    pub room: i32,
    /// Lines.
    pub lines: usize,
    /// Styles (build.rs `FONTS`).
    pub fonts: Vec<String>,
}

/// One text.
#[derive(Debug, Clone)]
pub struct Text {
    /// The English text as the code has it (`one||other` for a plural).
    pub key: String,
    /// Where it shows: the place's name, and an example of the widest `{0}`, `{1}` … there
    /// (`~key` for another text of this file).
    pub places: Vec<(String, Vec<String>)>,
    /// Its translations, in the order of [`LANGUAGES`] without English.
    pub to: [Option<String>; 7],
    /// File and line, for messages.
    pub at: String,
}

/// Everything in the files.
#[derive(Debug, Clone, Default)]
pub struct Texts {
    /// Places.
    pub places: Vec<Place>,
    /// Texts.
    pub texts: Vec<Text>,
}

/// Reads one file into `out`. `Err` names the file and the line.
pub fn parse(file: &str, src: &str, out: &mut Texts) -> Result<(), String> {
    let mut open = false;
    for (n, line) in src.lines().enumerate() {
        let at = format!("{file}:{}", n + 1);
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(key) = line.strip_prefix("== ") {
            if out.texts.iter().any(|t| t.key == key) {
                return Err(format!("{at}: twice: {key}"));
            }
            out.texts.push(Text {
                key: key.into(),
                places: Vec::new(),
                to: Default::default(),
                at,
            });
            open = true;
            continue;
        }
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        if word == "place" {
            let mut p = rest.split_whitespace();
            let (Some(name), Some(room), Some(lines)) = (p.next(), p.next(), p.next()) else {
                return Err(format!("{at}: place NAME ROOM LINES STYLE..."));
            };
            out.places.push(Place {
                name: name.into(),
                room: room.parse().map_err(|_| format!("{at}: bad room"))?,
                lines: lines.parse().map_err(|_| format!("{at}: bad lines"))?,
                fonts: p.map(str::to_string).collect(),
            });
            continue;
        }
        let Some(t) = out.texts.last_mut().filter(|_| open) else {
            return Err(format!("{at}: expected `== English text`"));
        };
        if word == "@" {
            let (name, args) = rest.split_once(' ').unwrap_or((rest, ""));
            let args = args.split('|').map(|a| a.trim().to_string());
            t.places
                .push((name.into(), args.filter(|a| !a.is_empty()).collect()));
        } else if let Some(i) = LANGUAGES[1..].iter().position(|l| l.0 == word) {
            if t.to[i].replace(rest.into()).is_some() {
                return Err(format!("{at}: {word} twice"));
            }
        } else {
            return Err(format!("{at}: not a language: {word}"));
        }
    }
    Ok(())
}

/// `key` without its context: `STOP@lap` is `STOP` on the lap screen.
pub fn english(key: &str) -> &str {
    key.split('@').next().unwrap_or(key)
}

/// `text` with `{0}`, `{1}` … replaced.
pub fn fill(text: &str, args: &[String]) -> String {
    let mut s = text.to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

impl Texts {
    /// The place called `name`.
    pub fn place(&self, name: &str) -> Option<&Place> {
        self.places.iter().find(|p| p.name == name)
    }

    /// Every form of text `t` in language `lang` (0 is English; no translation: English).
    pub fn forms(&self, t: &Text, lang: usize) -> Vec<String> {
        let s = match lang.checked_sub(1).and_then(|i| t.to[i].as_deref()) {
            Some(s) => s,
            None => english(&t.key),
        };
        s.split(FORMS).map(str::to_string).collect()
    }

    /// Every way text `t` shows in `lang`, with the place's example values filled in: the
    /// place and the lines of text. `f` changes the text and each value before that.
    pub fn shown(
        &self,
        t: &Text,
        lang: usize,
        f: &mut impl FnMut(&str) -> String,
    ) -> Vec<(&Place, String)> {
        let mut out = Vec::new();
        for (name, args) in &t.places {
            let place = self
                .place(name)
                .unwrap_or_else(|| panic!("{}: no place `{name}`", t.at));
            let args: Vec<String> = args
                .iter()
                .map(|a| match a.strip_prefix('~') {
                    None => f(a),
                    Some(k) => {
                        let o = self.texts.iter().find(|o| o.key == k);
                        let o = o.unwrap_or_else(|| panic!("{}: no text `{k}`", t.at));
                        let own = o.places.first().map_or(&[][..], |p| &p.1);
                        fill(&f(&self.forms(o, lang).pop().unwrap_or_default()), own)
                    }
                })
                .collect();
            for form in self.forms(t, lang) {
                out.push((place, fill(&f(&form), &args)));
            }
        }
        out
    }
}
