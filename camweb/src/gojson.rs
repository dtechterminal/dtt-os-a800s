//! Request-body decoding with the behaviour of the Go binary's
//! `json.NewDecoder(io.LimitReader(body, 1<<20)).Decode(&req)` into an
//! anonymous struct, as built by the Go 1.27 toolchain:
//!
//! - only the first JSON value is read; whatever follows it is ignored;
//! - the value's syntax is checked in full before any field is assigned,
//!   with Go's error texts ("invalid character 'b' looking for beginning of
//!   object key string", "unexpected EOF", "exceeded max depth", ...);
//! - object keys match struct fields case-insensitively (Unicode simple
//!   folding, so U+212A KELVIN SIGN matches `k`), the last match wins, and
//!   unknown keys are skipped;
//! - `null` leaves strings and ints alone and resets pointers, slices and
//!   maps; a repeated map field merges into the existing map;
//! - invalid UTF-8 and lone surrogates become U+FFFD, one per bad byte;
//! - the first type mismatch in input order is reported, with the path of
//!   keys as written in the input.
//!
//! Tests: `tests/unit.rs` replays `tests/data/go_json_decode.json`, which
//! the Go toolchain produced from the same inputs.

use std::collections::BTreeMap;

use crate::httputil::{for_each_go_rune, go_quote_bytes, push_go_quoted_char};

/// Go's encoding/json nesting limit.
const MAX_DEPTH: usize = 10_000;

/// The type of a struct field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `string`
    Str,
    /// `int` (the platform's word size, like Go's `int`)
    Int,
    /// `*string`
    OptStr,
    /// `[]string`
    StrList,
    /// `map[string]string`
    StrMap,
}

impl Kind {
    fn go_name(self) -> &'static str {
        match self {
            Kind::Str | Kind::OptStr => "string",
            Kind::Int => "int",
            Kind::StrList => "[]string",
            Kind::StrMap => "map[string]string",
        }
    }
}

/// A decoded field value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Str(String),
    Int(i64),
    OptStr(Option<String>),
    StrList(Vec<String>),
    StrMap(Option<BTreeMap<String, String>>),
}

impl Field {
    fn zero(k: Kind) -> Field {
        match k {
            Kind::Str => Field::Str(String::new()),
            Kind::Int => Field::Int(0),
            Kind::OptStr => Field::OptStr(None),
            Kind::StrList => Field::StrList(Vec::new()),
            Kind::StrMap => Field::StrMap(None),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Tok {
    ObjStart,
    ObjEnd,
    ArrStart,
    ArrEnd,
    Key(String),
    Str(String),
    Num(String),
    Bool,
    Null,
}

impl Tok {
    fn kind_name(&self) -> &'static str {
        match self {
            Tok::ObjStart => "object",
            Tok::ArrStart => "array",
            Tok::Str(_) => "string",
            Tok::Num(_) => "number",
            Tok::Bool => "bool",
            _ => "null",
        }
    }
}

const UNEXPECTED_EOF: &str = "unexpected EOF";

/// Go's quoteChar: the character at `b[i..]` (or the invalid byte) in
/// single quotes.
fn quote_char(b: &[u8], i: usize) -> String {
    let end = (i + 4).min(b.len());
    let mut first = None;
    for_each_go_rune(&b[i..end], |r| {
        if first.is_none() {
            first = Some(r);
        }
    });
    match first {
        Some(Ok('\'')) => "'\\''".into(),
        Some(Ok('"')) => "'\"'".into(),
        Some(Ok(c)) => {
            let mut s = String::from("'");
            push_go_quoted_char(&mut s, c, '"');
            s.push('\'');
            s
        }
        Some(Err(byte)) => format!("'\\x{byte:02x}'"),
        None => "''".into(),
    }
}

fn invalid_char(b: &[u8], i: usize, context: &str) -> String {
    format!("invalid character {} {context}", quote_char(b, i))
}

/// strconv.CanBackquote
fn can_backquote(b: &[u8]) -> bool {
    let mut ok = true;
    for_each_go_rune(b, |r| match r {
        Err(_) => ok = false,
        Ok(c) => {
            if c == '`' || c == '\u{feff}' || c == '\x7f' || (c < ' ' && c != '\t') {
                ok = false;
            }
        }
    });
    ok
}

fn invalid_escape(seq: &[u8]) -> String {
    let q = if can_backquote(seq) {
        format!("`{}`", String::from_utf8_lossy(seq))
    } else {
        go_quote_bytes(seq)
    };
    format!("invalid escape sequence {q} in string")
}

struct Scanner<'a> {
    b: &'a [u8],
    i: usize,
}

impl Scanner<'_> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Result<u8, String> {
        self.b
            .get(self.i)
            .copied()
            .ok_or_else(|| UNEXPECTED_EOF.to_string())
    }

    fn literal(&mut self, word: &'static str) -> Result<(), String> {
        for (k, &want) in word.as_bytes().iter().enumerate().skip(1) {
            let at = self.i + k;
            match self.b.get(at) {
                None => return Err(UNEXPECTED_EOF.into()),
                Some(&c) if c == want => {}
                Some(_) => {
                    let ctx = format!(
                        "in literal {word} (expecting {})",
                        quote_char(word.as_bytes(), k)
                    );
                    return Err(invalid_char(self.b, at, &ctx));
                }
            }
        }
        self.i += word.len();
        Ok(())
    }

    fn digits(&mut self, required: bool) -> Result<(), String> {
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if required && self.i == start {
            self.peek()?;
            return Err(invalid_char(self.b, self.i, "in numeric literal"));
        }
        Ok(())
    }

    fn number(&mut self) -> Result<String, String> {
        let start = self.i;
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        if self.peek()? == b'0' {
            self.i += 1;
        } else {
            self.digits(true)?;
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            self.digits(true)?;
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            self.digits(true)?;
        }
        Ok(String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let h = self.b.get(at..at + 4)?;
        let s = std::str::from_utf8(h).ok()?;
        if !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(s, 16).ok()
    }

    /// Reads a string starting at the opening quote.
    fn string(&mut self) -> Result<String, String> {
        self.i += 1;
        let mut raw: Vec<u8> = Vec::new();
        loop {
            let c = self.peek()?;
            match c {
                b'"' => {
                    self.i += 1;
                    break;
                }
                b'\\' => {
                    let e = *self.b.get(self.i + 1).ok_or(UNEXPECTED_EOF)?;
                    let simple = match e {
                        b'"' => Some(b'"'),
                        b'\\' => Some(b'\\'),
                        b'/' => Some(b'/'),
                        b'b' => Some(8),
                        b'f' => Some(12),
                        b'n' => Some(b'\n'),
                        b'r' => Some(b'\r'),
                        b't' => Some(b'\t'),
                        _ => None,
                    };
                    if let Some(s) = simple {
                        raw.push(s);
                        self.i += 2;
                        continue;
                    }
                    if e != b'u' {
                        return Err(invalid_escape(&self.b[self.i..self.i + 2]));
                    }
                    let r = self.unicode_escape()?;
                    let mut buf = [0u8; 4];
                    raw.extend_from_slice(r.encode_utf8(&mut buf).as_bytes());
                }
                c if c < 0x20 => return Err(invalid_char(self.b, self.i, "in string")),
                c => {
                    raw.push(c);
                    self.i += 1;
                }
            }
        }
        let mut out = String::with_capacity(raw.len());
        for_each_go_rune(&raw, |r| out.push(r.unwrap_or('\u{fffd}')));
        Ok(out)
    }

    /// Reads `\uXXXX` (and a following low surrogate) at `self.i`.
    fn unicode_escape(&mut self) -> Result<char, String> {
        let avail = &self.b[self.i..(self.i + 6).min(self.b.len())];
        let Some(v) = self.hex4(self.i + 2) else {
            if avail.len() < 6 && avail[2..].iter().all(u8::is_ascii_hexdigit) {
                return Err(UNEXPECTED_EOF.into());
            }
            return Err(invalid_escape(avail));
        };
        self.i += 6;
        if (0xd800..0xdc00).contains(&v)
            && self.b.get(self.i..self.i + 2) == Some(b"\\u")
            && let Some(lo) = self.hex4(self.i + 2)
            && (0xdc00..0xe000).contains(&lo)
        {
            self.i += 6;
            let c = 0x10000 + ((v - 0xd800) << 10) + (lo - 0xdc00);
            return Ok(char::from_u32(c).unwrap_or('\u{fffd}'));
        }
        Ok(char::from_u32(v).unwrap_or('\u{fffd}'))
    }

    /// Scans the first JSON value into tokens.
    fn scan(mut self) -> Result<Vec<Tok>, String> {
        let mut toks = Vec::new();
        let mut stack: Vec<u8> = Vec::new();
        self.skip_ws();
        if self.i >= self.b.len() {
            return Err("EOF".into());
        }
        'value: loop {
            self.skip_ws();
            let c = self.peek()?;
            match c {
                b'{' | b'[' => {
                    if stack.len() >= MAX_DEPTH {
                        return Err("exceeded max depth".into());
                    }
                    self.i += 1;
                    stack.push(c);
                    self.skip_ws();
                    let n = self.peek()?;
                    if c == b'{' {
                        toks.push(Tok::ObjStart);
                        if n == b'}' {
                            self.i += 1;
                            stack.pop();
                            toks.push(Tok::ObjEnd);
                        } else {
                            self.key(&mut toks)?;
                            continue 'value;
                        }
                    } else {
                        toks.push(Tok::ArrStart);
                        if n == b']' {
                            self.i += 1;
                            stack.pop();
                            toks.push(Tok::ArrEnd);
                        } else {
                            continue 'value;
                        }
                    }
                }
                b'"' => toks.push(Tok::Str(self.string()?)),
                b't' => {
                    self.literal("true")?;
                    toks.push(Tok::Bool);
                }
                b'f' => {
                    self.literal("false")?;
                    toks.push(Tok::Bool);
                }
                b'n' => {
                    self.literal("null")?;
                    toks.push(Tok::Null);
                }
                b'-' | b'0'..=b'9' => toks.push(Tok::Num(self.number()?)),
                _ => {
                    return Err(invalid_char(
                        self.b,
                        self.i,
                        "looking for beginning of value",
                    ));
                }
            }
            // After a complete value: close containers or move to the next one.
            loop {
                let Some(&top) = stack.last() else {
                    return Ok(toks);
                };
                self.skip_ws();
                let c = self.peek()?;
                match (top, c) {
                    (b'{', b',') => {
                        self.i += 1;
                        self.skip_ws();
                        self.peek()?;
                        self.key(&mut toks)?;
                        continue 'value;
                    }
                    (b'[', b',') => {
                        self.i += 1;
                        continue 'value;
                    }
                    (b'{', b'}') | (b'[', b']') => {
                        self.i += 1;
                        stack.pop();
                        toks.push(if top == b'{' {
                            Tok::ObjEnd
                        } else {
                            Tok::ArrEnd
                        });
                    }
                    (b'{', _) => {
                        return Err(invalid_char(self.b, self.i, "after object key:value pair"));
                    }
                    _ => return Err(invalid_char(self.b, self.i, "after array element")),
                }
            }
        }
    }

    /// Reads `"key"` and the colon after it; the next byte is not EOF.
    fn key(&mut self, toks: &mut Vec<Tok>) -> Result<(), String> {
        if self.b[self.i] != b'"' {
            return Err(invalid_char(
                self.b,
                self.i,
                "looking for beginning of object key string",
            ));
        }
        let k = self.string()?;
        self.skip_ws();
        if self.peek()? != b':' {
            return Err(invalid_char(self.b, self.i, "after object key"));
        }
        self.i += 1;
        toks.push(Tok::Key(k));
        Ok(())
    }
}

/// Go's case-insensitive field match for an ASCII field name.
fn fold_eq(key: &str, field: &str) -> bool {
    let mut k = key.chars();
    for f in field.bytes().map(|b| b.to_ascii_lowercase()) {
        let Some(c) = k.next() else { return false };
        let ok = match c {
            '\u{212a}' => f == b'k',
            '\u{17f}' => f == b's',
            c => c.is_ascii() && c.to_ascii_lowercase() as u8 == f,
        };
        if !ok {
            return false;
        }
    }
    k.next().is_none()
}

/// Index just past the value starting at `toks[i]`.
fn skip(toks: &[Tok], mut i: usize) -> usize {
    let mut depth = 0usize;
    loop {
        match toks[i] {
            Tok::ObjStart | Tok::ArrStart => depth += 1,
            Tok::ObjEnd | Tok::ArrEnd => depth -= 1,
            _ => {}
        }
        i += 1;
        if depth == 0 {
            return i;
        }
    }
}

fn field_err(what: &str, path: &str, want: &str) -> String {
    format!("json: cannot unmarshal {what} into Go struct field .{path} of type {want}")
}

/// A decoded request: the struct's fields by name.
#[derive(Debug)]
pub struct Decoded(Vec<(&'static str, Field)>);

impl Decoded {
    fn get(&self, name: &str) -> Option<&Field> {
        self.0.iter().find(|(n, _)| *n == name).map(|(_, f)| f)
    }

    pub fn string(&self, name: &str) -> String {
        match self.get(name) {
            Some(Field::Str(s)) => s.clone(),
            _ => String::new(),
        }
    }

    pub fn int(&self, name: &str) -> i64 {
        match self.get(name) {
            Some(Field::Int(v)) => *v,
            _ => 0,
        }
    }

    pub fn opt_string(&self, name: &str) -> Option<String> {
        match self.get(name) {
            Some(Field::OptStr(s)) => s.clone(),
            _ => None,
        }
    }

    pub fn string_list(&self, name: &str) -> Vec<String> {
        match self.get(name) {
            Some(Field::StrList(v)) => v.clone(),
            _ => Vec::new(),
        }
    }

    pub fn string_map(&self, name: &str) -> Option<BTreeMap<String, String>> {
        match self.get(name) {
            Some(Field::StrMap(m)) => m.clone(),
            _ => None,
        }
    }

    pub fn fields(&self) -> &[(&'static str, Field)] {
        &self.0
    }
}

/// Decodes `body` into a struct with `fields` (Go field names). `go_type`
/// is the struct as Go prints it, e.g. `struct { Action string }`.
pub fn decode(
    body: &[u8],
    go_type: &str,
    fields: &[(&'static str, Kind)],
) -> Result<Decoded, String> {
    let toks = Scanner { b: body, i: 0 }.scan()?;
    let mut out = Decoded(fields.iter().map(|&(n, k)| (n, Field::zero(k))).collect());
    match &toks[0] {
        Tok::Null => return Ok(out),
        Tok::ObjStart => {}
        t => {
            return Err(format!(
                "json: cannot unmarshal {} into Go value of type {go_type}",
                t.kind_name()
            ));
        }
    }
    let mut i = 1;
    while let Tok::Key(key) = &toks[i] {
        i += 1;
        let next = skip(&toks, i);
        let Some(idx) = fields.iter().position(|(n, _)| fold_eq(key, n)) else {
            i = next;
            continue;
        };
        let (kind, slot) = (fields[idx].1, &mut out.0[idx].1);
        let tok = &toks[i];
        match (kind, tok, slot) {
            (Kind::Str | Kind::Int, Tok::Null, _) => {}
            (Kind::OptStr, Tok::Null, s)
            | (Kind::StrList, Tok::Null, s)
            | (Kind::StrMap, Tok::Null, s) => *s = Field::zero(kind),
            (Kind::Str, Tok::Str(v), s) => *s = Field::Str(v.clone()),
            (Kind::OptStr, Tok::Str(v), s) => *s = Field::OptStr(Some(v.clone())),
            (Kind::Int, Tok::Num(lit), s) => match lit.parse::<isize>() {
                Ok(v) => *s = Field::Int(v as i64),
                Err(_) => return Err(field_err(&format!("number {lit}"), key, "int")),
            },
            (Kind::StrList, Tok::ArrStart, s) => {
                let mut list = Vec::new();
                let mut j = i + 1;
                while toks[j] != Tok::ArrEnd {
                    match &toks[j] {
                        Tok::Str(v) => list.push(v.clone()),
                        Tok::Null => list.push(String::new()),
                        t => {
                            return Err(format!(
                                "json: cannot unmarshal {} into .{key}.{} of type string",
                                t.kind_name(),
                                list.len()
                            ));
                        }
                    }
                    j = skip(&toks, j);
                }
                *s = Field::StrList(list);
            }
            (Kind::StrMap, Tok::ObjStart, s) => {
                let mut map = match std::mem::replace(s, Field::StrMap(None)) {
                    Field::StrMap(Some(m)) => m,
                    _ => BTreeMap::new(),
                };
                let mut j = i + 1;
                while let Tok::Key(mk) = &toks[j] {
                    j += 1;
                    match &toks[j] {
                        Tok::Str(v) => {
                            map.insert(mk.clone(), v.clone());
                        }
                        Tok::Null => {
                            map.insert(mk.clone(), String::new());
                        }
                        t => {
                            return Err(field_err(t.kind_name(), &format!("{key}.{mk}"), "string"));
                        }
                    }
                    j = skip(&toks, j);
                }
                *s = Field::StrMap(Some(map));
            }
            (_, t, _) => return Err(field_err(t.kind_name(), key, kind.go_name())),
        }
        i = next;
    }
    Ok(out)
}
