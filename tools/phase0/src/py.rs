//! Small helpers that keep Python's text, number and container semantics, so the
//! output matches the former `phase0_host.py` character for character.

use std::collections::HashMap;
use std::hash::Hash;
use std::path::Path;

pub const MIB: i64 = 1024 * 1024;

/// `str.isspace()`: Unicode White_Space plus the ASCII separators 0x1c-0x1f.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `str.split()` with no argument.
pub fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|t| !t.is_empty()).collect()
}

/// `str.strip()` with no argument.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.splitlines()`.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            out.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' && matches!(it.peek(), Some(&(_, '\n'))) {
                it.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Lines as `for line in open(path)` yields them (after newline translation), without the `\n`.
pub fn file_lines(text: &str) -> Vec<&str> {
    let mut v: Vec<&str> = text.split('\n').collect();
    if v.last() == Some(&"") {
        v.pop();
    }
    v
}

/// `\r\n` and `\r` become `\n`, as Python's text mode does.
pub fn universal_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// `open(path, "r", errors="replace").read()`, or None when the file cannot be read.
pub fn read_text(path: &Path) -> Option<String> {
    let b = std::fs::read(path).ok()?;
    Some(universal_newlines(&String::from_utf8_lossy(&b)))
}

/// `bytes.decode("latin1")`.
pub fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// Leading ASCII digits of `s` (Python's `\d` on this tool's ASCII inputs).
pub fn leading_digits(s: &str) -> &str {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    &s[..n]
}

/// `int(s, base)` for bases 0, 10 and 16: optional sign, `0x` prefix, single `_` between digits.
pub fn parse_int(s: &str, base: u32) -> Option<i128> {
    let s = strip(s);
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let lower = s.to_ascii_lowercase();
    let (radix, body) = if (base == 16 || base == 0) && lower.starts_with("0x") {
        let b = &s[2..];
        (16, b.strip_prefix('_').unwrap_or(b))
    } else if base == 0 && (lower.starts_with("0o") || lower.starts_with("0b")) {
        let b = &s[2..];
        (
            if lower.starts_with("0o") { 8 } else { 2 },
            b.strip_prefix('_').unwrap_or(b),
        )
    } else {
        (if base == 0 { 10 } else { base }, s)
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let digits: String = body.chars().filter(|&c| c != '_').collect();
    if base == 0
        && radix == 10
        && digits.len() > 1
        && digits.starts_with('0')
        && digits.bytes().any(|c| c != b'0')
    {
        return None;
    }
    if digits.starts_with(['+', '-']) {
        return None;
    }
    let v = i128::from_str_radix(&digits, radix).ok()?;
    Some(if neg { -v } else { v })
}

/// `int(s)`; a malformed number stops the tool like the Python traceback did.
pub fn int10(s: &str) -> i64 {
    parse_int(s, 10)
        .and_then(|v| i64::try_from(v).ok())
        .unwrap_or_else(|| panic!("invalid literal for int() with base 10: {s:?}"))
}

/// `float(s)`.
pub fn float(s: &str) -> f64 {
    let t = strip(s);
    let ok_underscores = !t.contains('_')
        || t.as_bytes()
            .windows(3)
            .all(|w| w[1] != b'_' || (w[0].is_ascii_digit() && w[2].is_ascii_digit()))
            && !t.starts_with('_')
            && !t.ends_with('_');
    let cleaned: String = t.chars().filter(|&c| c != '_').collect();
    match cleaned.parse::<f64>() {
        Ok(v) if ok_underscores && !cleaned.is_empty() => v,
        _ => panic!("could not convert string to float: {s:?}"),
    }
}

/// `re.search(r"-?\d+", s)` converted with `int()`.
pub fn first_int(s: Option<&str>) -> Option<i64> {
    let s = s?;
    let d = s.bytes().position(|c| c.is_ascii_digit())?;
    let start = if d > 0 && s.as_bytes()[d - 1] == b'-' {
        d - 1
    } else {
        d
    };
    let digits = leading_digits(&s[d..]);
    Some(int10(&s[start..d + digits.len()]))
}

/// `repr(float)`.
pub fn float_str(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let e = format!("{x:e}");
    let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..16).contains(&exp) {
        let s = format!("{x}");
        if s.contains('.') { s } else { s + ".0" }
    } else {
        format!("{mant}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// `repr(str)`.
pub fn repr_str(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c if c.is_control() || c == '\u{ad}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// An int or float value, as Python keeps them apart (e.g. temperatures).
#[derive(Clone, Copy, Debug)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(x) => x,
        }
    }
    fn lt(self, other: Num) -> bool {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => a < b,
            (a, b) => a.f() < b.f(),
        }
    }
    pub fn sub(self, other: Num) -> Num {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => Num::Int(a - b),
            (a, b) => Num::Float(a.f() - b.f()),
        }
    }
}

impl std::fmt::Display for Num {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Num::Int(i) => write!(f, "{i}"),
            Num::Float(x) => f.write_str(&float_str(*x)),
        }
    }
}

/// `max(values)` (first of equal maxima).
pub fn num_max(v: &[Num]) -> Num {
    v[1..]
        .iter()
        .fold(v[0], |m, &x| if m.lt(x) { x } else { m })
}

/// `min(values)` (first of equal minima).
pub fn num_min(v: &[Num]) -> Num {
    v[1..]
        .iter()
        .fold(v[0], |m, &x| if x.lt(m) { x } else { m })
}

/// Neumaier step as in CPython's `sum()` for floats.
fn neumaier(total: &mut f64, c: &mut f64, x: f64) {
    let t = *total + x;
    if total.abs() >= x.abs() {
        *c += (*total - t) + x;
    } else {
        *c += (x - t) + *total;
    }
    *total = t;
}

fn finish(total: f64, c: f64) -> f64 {
    if c != 0.0 && c.is_finite() {
        total + c
    } else {
        total
    }
}

/// `sum(values)` over floats (CPython 3.12+ compensated summation).
pub fn fsum(v: &[f64]) -> f64 {
    let (mut t, mut c) = (0.0, 0.0);
    for &x in v {
        neumaier(&mut t, &mut c, x);
    }
    finish(t, c)
}

/// `sum(values)` over a mix of ints and floats.
pub fn num_sum(v: &[Num]) -> Num {
    let mut i: i64 = 0;
    let mut k = 0;
    while k < v.len() {
        match v[k] {
            Num::Int(x) => i += x,
            Num::Float(_) => break,
        }
        k += 1;
    }
    if k == v.len() {
        return Num::Int(i);
    }
    let (mut t, mut c) = (i as f64 + v[k].f(), 0.0);
    for x in &v[k + 1..] {
        neumaier(&mut t, &mut c, x.f());
    }
    Num::Float(finish(t, c))
}

/// `avg()` from the Python tool: `sum(values) / len(values)`, None when empty.
pub fn avg(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| fsum(v) / v.len() as f64)
}

pub fn num_avg(v: &[Num]) -> f64 {
    num_sum(v).f() / v.len() as f64
}

/// `max(values)` for floats, None when empty.
pub fn fmax(v: &[f64]) -> Option<f64> {
    let (&first, rest) = v.split_first()?;
    Some(rest.iter().fold(first, |m, &x| if x > m { x } else { m }))
}

/// `min(values)` for floats, None when empty.
pub fn fmin(v: &[f64]) -> Option<f64> {
    let (&first, rest) = v.split_first()?;
    Some(rest.iter().fold(first, |m, &x| if x < m { x } else { m }))
}

/// `pct()` from the Python tool: nearest-rank with banker's rounding.
pub fn pct(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let r = (p / 100.0 * (v.len() - 1) as f64).round_ties_even();
    let k = (r.max(0.0) as usize).min(v.len() - 1);
    Some(v[k])
}

/// `f1()` from the Python tool.
pub fn f1(x: Option<f64>, unit: &str) -> String {
    match x {
        None => "n/a".into(),
        Some(x) => format!("{x:.1}{unit}"),
    }
}

/// `os.path.basename(os.path.normpath(p))`.
pub fn norm_basename(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let initial = if p.starts_with("//") && !p.starts_with("///") {
        2
    } else if p.starts_with('/') {
        1
    } else {
        0
    };
    let mut comps: Vec<&str> = Vec::new();
    for c in p.split('/') {
        if c.is_empty() || c == "." {
            continue;
        }
        if c != ".." || (initial == 0 && comps.is_empty()) || comps.last() == Some(&"..") {
            comps.push(c);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    match comps.last() {
        Some(c) => (*c).to_string(),
        None if initial > 0 => String::new(),
        None => ".".into(),
    }
}

/// `os.path.basename(p)`.
pub fn basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// A dict that keeps insertion order, like Python's.
pub struct OMap<K, V> {
    keys: Vec<K>,
    map: HashMap<K, V>,
}

impl<K: Eq + Hash + Clone, V> Default for OMap<K, V> {
    fn default() -> Self {
        OMap {
            keys: Vec::new(),
            map: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone, V> OMap<K, V> {
    pub fn insert(&mut self, k: K, v: V) {
        if self.map.insert(k.clone(), v).is_none() {
            self.keys.push(k);
        }
    }
    pub fn get(&self, k: &K) -> Option<&V> {
        self.map.get(k)
    }
    pub fn contains(&self, k: &K) -> bool {
        self.map.contains_key(k)
    }
    pub fn entry_or(&mut self, k: K, f: impl FnOnce() -> V) -> &mut V {
        if !self.map.contains_key(&k) {
            self.keys.push(k.clone());
            self.map.insert(k.clone(), f());
        }
        self.map.get_mut(&k).expect("just inserted")
    }
    pub fn remove(&mut self, k: &K) {
        if self.map.remove(k).is_some() {
            self.keys.retain(|x| x != k);
        }
    }
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.keys.iter()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.keys.iter().map(|k| (k, &self.map[k]))
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.keys.iter().map(|k| &self.map[k])
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// Lower-case hex digest.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_semantics() {
        assert_eq!(
            splitlines("a\r\nb\rc\n\nd\x0be"),
            ["a", "b", "c", "", "d", "e"]
        );
        assert_eq!(split_ws("  a \x1c b\t"), ["a", "b"]);
        assert_eq!(parse_int("0x1F", 16), Some(31));
        assert_eq!(parse_int("1F", 16), Some(31));
        assert_eq!(parse_int("010", 0), None);
        assert_eq!(parse_int("0x20000", 0), Some(0x20000));
        assert_eq!(parse_int("-12", 10), Some(-12));
        assert_eq!(first_int(Some("Temperature -52 x")), Some(-52));
        assert_eq!(first_int(Some("a-b7")), Some(7));
        assert_eq!(float_str(45.0), "45.0");
        assert_eq!(float_str(1e16), "1e+16");
        assert_eq!(float_str(1e-5), "1e-05");
        assert_eq!(float_str(45.123), "45.123");
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("a\tb"), "'a\\tb'");
        assert_eq!(norm_basename("/x/y/"), "y");
        assert_eq!(norm_basename("a/.."), ".");
        assert_eq!(norm_basename("/"), "");
        assert_eq!(pct(&[1.0, 2.0, 3.0, 4.0], 50.0), Some(3.0)); // round(1.5) == 2
        assert_eq!(pct(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 50.0), Some(3.0)); // round(2.5) == 2
        assert_eq!(fsum(&[0.1; 10]), 1.0);
    }
}
