//! HTTP plumbing shared by all routes: the response body type, Go-compatible
//! JSON encoding, request decoding and the small URL helpers the Go standard
//! library provided (query parsing, path cleaning, Basic auth, media types).

use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use hyper::body::{Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::{HeaderMap, Response, StatusCode};
use serde::Serialize;
use tokio::sync::mpsc;

pub type Resp = Response<Body>;

/// Response body: a buffer, or a stream of chunks from a producer task.
pub enum Body {
    Full(Option<Bytes>),
    Chan(mpsc::Receiver<Bytes>),
    /// [`Body::Chan`] with something that is dropped with the body: at once when the client
    /// closes the connection, whatever the producer is doing then.
    Held(mpsc::Receiver<Bytes>, Box<dyn Send>),
}

impl Body {
    pub fn empty() -> Body {
        Body::Full(None)
    }
    pub fn from_vec(v: Vec<u8>) -> Body {
        Body::Full(Some(Bytes::from(v)))
    }
}

impl hyper::body::Body for Body {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.get_mut() {
            Body::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            Body::Chan(rx) | Body::Held(rx, _) => {
                rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self, Body::Full(None))
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Body::Full(Some(b)) => SizeHint::with_exact(b.len() as u64),
            Body::Full(None) => SizeHint::with_exact(0),
            Body::Chan(_) | Body::Held(..) => SizeHint::default(),
        }
    }
}

pub fn set(h: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        h.insert(name, v);
    }
}

pub fn set_static(h: &mut HeaderMap, name: &'static str, value: &'static str) {
    h.insert(
        HeaderName::from_static(name),
        HeaderValue::from_static(value),
    );
}

pub fn response(code: StatusCode, headers: HeaderMap, body: Body) -> Resp {
    let mut r = Response::new(body);
    *r.status_mut() = code;
    *r.headers_mut() = headers;
    r
}

// ---- JSON --------------------------------------------------------------------

/// serde_json formatter that writes what Go's encoding/json writes: `<`, `>`,
/// `&`, U+2028 and U+2029 escaped, and floats in Go's shortest format
/// (`6`, not `6.0`).
struct GoFormatter;

impl serde_json::ser::Formatter for GoFormatter {
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut last = 0;
        for (i, c) in fragment.char_indices() {
            let esc = match c {
                '<' => "\\u003c",
                '>' => "\\u003e",
                '&' => "\\u0026",
                '\u{2028}' => "\\u2028",
                '\u{2029}' => "\\u2029",
                _ => continue,
            };
            w.write_all(&fragment.as_bytes()[last..i])?;
            w.write_all(esc.as_bytes())?;
            last = i + c.len_utf8();
        }
        w.write_all(&fragment.as_bytes()[last..])
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, v: f64) -> io::Result<()> {
        w.write_all(go_float(v).as_bytes())
    }

    fn write_f32<W: ?Sized + io::Write>(&mut self, w: &mut W, v: f32) -> io::Result<()> {
        w.write_all(go_float(f64::from(v)).as_bytes())
    }
}

/// Formats a finite float like Go's encoding/json.
pub fn go_float(v: f64) -> String {
    let a = v.abs();
    if a == 0.0 || (1e-6..1e21).contains(&a) {
        return format!("{v}");
    }
    // Exponent form: Go writes 1e+21 and 1e-7.
    let s = format!("{v:e}");
    match s.split_once('e') {
        Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
        _ => s,
    }
}

/// Encodes `v` like Go's json.Encoder.Encode (including the trailing newline).
pub fn go_json<T: Serialize + ?Sized>(v: &T) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, GoFormatter);
    if v.serialize(&mut ser).is_err() {
        return Vec::new();
    }
    out.push(b'\n');
    out
}

/// writeJSON: 200, application/json, no-store.
pub fn json_ok<T: Serialize + ?Sized>(v: &T) -> Resp {
    let mut h = HeaderMap::new();
    set_static(&mut h, "content-type", "application/json");
    set_static(&mut h, "cache-control", "no-store");
    response(StatusCode::OK, h, Body::from_vec(go_json(v)))
}

/// writeErr: `{"error": msg}` with the given status.
pub fn json_err(code: StatusCode, msg: &str) -> Resp {
    let mut h = HeaderMap::new();
    set_static(&mut h, "content-type", "application/json");
    let mut m = BTreeMap::new();
    m.insert("error", msg);
    response(code, h, Body::from_vec(go_json(&m)))
}

/// http.Error: plain text, nosniff, message plus newline.
pub fn http_error(code: StatusCode, msg: &str) -> Resp {
    http_error_with(HeaderMap::new(), code, msg)
}

pub fn http_error_with(mut h: HeaderMap, code: StatusCode, msg: &str) -> Resp {
    h.remove(header::CONTENT_LENGTH);
    set_static(&mut h, "content-type", "text/plain; charset=utf-8");
    set_static(&mut h, "x-content-type-options", "nosniff");
    response(code, h, Body::from_vec(format!("{msg}\n").into_bytes()))
}

pub fn not_found() -> Resp {
    http_error(StatusCode::NOT_FOUND, "404 page not found")
}

/// Reads at most `limit` bytes of a request body (io.LimitReader semantics:
/// the rest is left unread).
pub async fn read_body_limited(body: &mut Incoming, limit: usize) -> Result<Vec<u8>, String> {
    use hyper::body::Body as _;
    let mut out = Vec::new();
    while out.len() < limit {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx)).await;
        match frame {
            None => break,
            Some(Err(e)) => return Err(e.to_string()),
            Some(Ok(f)) => {
                if let Ok(d) = f.into_data() {
                    out.extend_from_slice(&d);
                }
            }
        }
    }
    out.truncate(limit);
    Ok(out)
}

// ---- URL helpers --------------------------------------------------------------

fn unhex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes `s`; `plus` turns '+' into ' ' (query strings).
/// Invalid escapes give `None`, as in Go's url.Unescape.
pub fn unescape(s: &str, plus: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hi = unhex(*b.get(i + 1)?)?;
                let lo = unhex(*b.get(i + 2)?)?;
                out.push(hi << 4 | lo);
                i += 3;
            }
            b'+' if plus => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Parsed query string (url.ParseQuery; invalid pairs are dropped, as
/// `r.URL.Query()` does).
#[derive(Default, Debug)]
pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(raw: &str) -> Query {
        let mut q = Vec::new();
        for part in raw.split('&') {
            if part.is_empty() || part.contains(';') {
                continue;
            }
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            if let (Some(k), Some(v)) = (unescape(k, true), unescape(v, true)) {
                q.push((k, v));
            }
        }
        Query(q)
    }

    /// First value for `key`, or "".
    pub fn get(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

/// strconv.Atoi as used by the Go handlers: syntax errors give 0, out of
/// range values saturate.
pub fn go_atoi(s: &str) -> i64 {
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return 0;
    }
    match s.parse::<i64>() {
        Ok(v) => v,
        Err(_) if neg => i64::MIN,
        Err(_) => i64::MAX,
    }
}

/// Go's path.Clean (lexical).
pub fn path_clean(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|s| *s != "..") {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

/// The ServeMux's cleanPath: path.Clean on a rooted path, keeping a
/// trailing slash.
pub fn mux_clean_path(p: &str) -> String {
    if p.is_empty() {
        return "/".into();
    }
    let p2 = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    };
    let mut np = path_clean(&p2);
    if p2.ends_with('/') && np != "/" {
        np.push('/');
    }
    np
}

/// path.Ext: the suffix from the final dot in the last element.
pub fn path_ext(name: &str) -> &str {
    let base_start = name.rfind('/').map_or(0, |i| i + 1);
    match name[base_start..].rfind('.') {
        Some(i) => &name[base_start + i..],
        None => "",
    }
}

/// Request.BasicAuth: the password of a well-formed Basic header.
pub fn basic_auth_password(h: &HeaderMap) -> Option<String> {
    use base64::Engine as _;
    let v = h.get(header::AUTHORIZATION)?.to_str().ok()?;
    if v.len() < 6 || !v[..6].eq_ignore_ascii_case("basic ") {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&v[6..])
        .ok()?;
    let s = String::from_utf8_lossy(&raw).into_owned();
    let (_, pass) = s.split_once(':')?;
    Some(pass.to_string())
}

/// crypto/subtle.ConstantTimeCompare.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn is_token_char(c: char) -> bool {
    c.is_ascii() && c > ' ' && c != '\x7f' && !"()<>@,;:\\\"/[]?=".contains(c)
}

/// mime.FormatMediaType("attachment", {"filename": name}).
pub fn attachment_disposition(name: &str) -> String {
    if !name.is_empty() && name.chars().all(is_token_char) {
        return format!("attachment; filename={name}");
    }
    let needs_encoding = name
        .bytes()
        .any(|b| !(b' '..=b'~').contains(&b) && b != b'\t');
    if needs_encoding {
        let mut s = String::from("attachment; filename*=utf-8''");
        for b in name.bytes() {
            let c = char::from(b);
            if b.is_ascii() && is_token_char(c) && !"*'%".contains(c) {
                s.push(c);
            } else {
                s.push_str(&format!("%{b:02X}"));
            }
        }
        return s;
    }
    let mut s = String::from("attachment; filename=\"");
    for c in name.chars() {
        if c == '"' || c == '\\' {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s
}

/// The extension table used for Content-Type. Go's mime package combines a
/// built-in table with the system's mime.types; this is the result on a
/// system that has the usual entries (macOS, most Linux distributions).
pub fn mime_by_ext(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        ".avif" => "image/avif",
        ".css" => "text/css; charset=utf-8",
        ".gif" => "image/gif",
        ".htm" | ".html" => "text/html; charset=utf-8",
        ".jpeg" | ".jpg" => "image/jpeg",
        ".js" | ".mjs" => "text/javascript; charset=utf-8",
        ".json" => "application/json",
        ".mov" => "video/quicktime",
        ".mp4" => "video/mp4",
        ".pdf" => "application/pdf",
        ".png" => "image/png",
        ".svg" => "image/svg+xml",
        ".ts" => "video/mp2t",
        ".txt" => "text/plain; charset=utf-8",
        ".wasm" => "application/wasm",
        ".webp" => "image/webp",
        ".xml" => "text/xml; charset=utf-8",
        _ => return None,
    })
}

/// strconv.Quote (Go's %q) for the strings that appear in error messages.
pub fn go_quote(s: &str) -> String {
    go_quote_bytes(s.as_bytes())
}

/// Go's strconv.Quote over bytes that may not be valid UTF-8: each invalid
/// byte is written as `\xNN`.
pub fn go_quote_bytes(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() + 2);
    out.push('"');
    for_each_go_rune(b, |r| match r {
        Err(byte) => out.push_str(&format!("\\x{byte:02x}")),
        Ok(c) => push_go_quoted_char(&mut out, c, '"'),
    });
    out.push('"');
    out
}

/// Walks `b` rune by rune as Go's utf8.DecodeRune does: an invalid or
/// truncated sequence yields one `Err(byte)` per byte.
pub fn for_each_go_rune(mut b: &[u8], mut f: impl FnMut(Result<char, u8>)) {
    while !b.is_empty() {
        match std::str::from_utf8(b) {
            Ok(s) => {
                s.chars().for_each(|c| f(Ok(c)));
                return;
            }
            Err(e) => {
                let ok = e.valid_up_to();
                std::str::from_utf8(&b[..ok])
                    .unwrap_or_default()
                    .chars()
                    .for_each(|c| f(Ok(c)));
                f(Err(b[ok]));
                b = &b[ok + 1..];
            }
        }
    }
}

/// Appends `c` as Go's strconv.Quote would, with `quote` as the quote
/// character that needs escaping.
pub fn push_go_quoted_char(out: &mut String, c: char, quote: char) {
    match c {
        c if c == quote => {
            out.push('\\');
            out.push(c);
        }
        '\\' => out.push_str("\\\\"),
        '\x07' => out.push_str("\\a"),
        '\x08' => out.push_str("\\b"),
        '\x0c' => out.push_str("\\f"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\x0b' => out.push_str("\\v"),
        c if (c as u32) < 0x20 || c == '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
        c if !is_go_print(c) => {
            let v = c as u32;
            if v < 0x10000 {
                out.push_str(&format!("\\u{v:04x}"));
            } else {
                out.push_str(&format!("\\U{v:08x}"));
            }
        }
        c => out.push(c),
    }
}

/// Go's unicode.IsPrint for the characters a request can plausibly contain:
/// controls, spaces other than U+0020, format characters, private use and
/// noncharacters are not printable. Unassigned code points are treated as
/// printable (Go would escape them); there is no Unicode table here.
pub fn is_go_print(c: char) -> bool {
    let v = c as u32;
    if v < 0x80 {
        return (0x20..0x7f).contains(&v);
    }
    !matches!(v,
        0x80..=0xa0 | 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2
        | 0x1680 | 0x180e | 0x2000..=0x200f | 0x2028..=0x202f | 0x205f..=0x2064 | 0x2066..=0x206f
        | 0x3000 | 0xd800..=0xf8ff | 0xfdd0..=0xfdef | 0xfeff | 0xfff9..=0xfffb
        | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a
        | 0xe0001 | 0xe0020..=0xe007f | 0xf0000..)
        && v & 0xfffe != 0xfffe
}
