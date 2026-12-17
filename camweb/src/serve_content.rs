//! Port of Go's http.ServeContent: Last-Modified, the conditional headers
//! (If-Match, If-Unmodified-Since, If-None-Match, If-Modified-Since,
//! If-Range) and single byte ranges (206 with Content-Range). Files are read
//! in 64 KiB chunks and streamed with back-pressure, so a download holds at
//! most a few chunks in memory.
//!
//! Multi-range requests are ignored (full 200 response), as in the Go
//! binary: go.mod says `go 1.22`, so Go 1.26+ toolchains apply the old
//! default `GODEBUG=httpservecontentmaxranges=1`, and a Range header with
//! more than one range (counted by commas, before parsing) is dropped.

use std::io::SeekFrom;

use hyper::body::Bytes;
use hyper::header::{self, HeaderMap};
use hyper::{Method, StatusCode};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio::sync::mpsc;

use crate::httputil::{Body, Resp, http_error_with, mime_by_ext, path_ext, response, set};
use crate::sys::{http_date, parse_http_date};

/// Where the bytes come from.
pub enum Source {
    Mem(&'static [u8]),
    File(tokio::fs::File),
    /// Called with the part to send once the response is known to have a body; dropped
    /// unused for 304/412/416 and HEAD.
    Lazy(Box<dyn FnOnce(HttpRange) -> Body + Send>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HttpRange {
    pub start: u64,
    pub length: u64,
}

impl HttpRange {
    fn content_range(&self, size: u64) -> String {
        format!(
            "bytes {}-{}/{}",
            self.start,
            self.start + self.length - 1,
            size
        )
    }
}

pub const ERR_NO_OVERLAP: &str = "invalid range: failed to overlap";
const ERR_INVALID: &str = "invalid range";
/// Go's `httpservecontentmaxranges` for a `go 1.22` module (see the module docs).
const MAX_RANGES: usize = 1;

fn trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r'])
}

/// Parses a Range header against a body of `size` bytes (Go parseRange).
pub fn parse_range(s: &str, size: u64) -> Result<Vec<HttpRange>, &'static str> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let Some(spec) = s.strip_prefix("bytes=") else {
        return Err(ERR_INVALID);
    };
    if spec.matches(',').count() + 1 > MAX_RANGES {
        return Ok(Vec::new()); // too many ranges: ignore the header
    }
    let size = size as i64;
    let mut ranges = Vec::new();
    let mut no_overlap = false;
    for ra in spec.split(',') {
        let ra = trim(ra);
        if ra.is_empty() {
            continue;
        }
        let Some((start, end)) = ra.split_once('-') else {
            return Err(ERR_INVALID);
        };
        let (start, end) = (trim(start), trim(end));
        let r = if start.is_empty() {
            // suffix range: the last `end` bytes
            if end.is_empty() || end.starts_with('-') {
                return Err(ERR_INVALID);
            }
            let mut i = end.parse::<i64>().map_err(|_| ERR_INVALID)?;
            if i < 0 {
                return Err(ERR_INVALID);
            }
            if i > size {
                i = size;
            }
            HttpRange {
                start: (size - i) as u64,
                length: i as u64,
            }
        } else {
            let i = start.parse::<i64>().map_err(|_| ERR_INVALID)?;
            if i < 0 {
                return Err(ERR_INVALID);
            }
            if i >= size {
                // If the range begins after the size of the content, it
                // does not overlap.
                no_overlap = true;
                continue;
            }
            let length = if end.is_empty() {
                size - i
            } else {
                let mut e = end.parse::<i64>().map_err(|_| ERR_INVALID)?;
                if i > e {
                    return Err(ERR_INVALID);
                }
                if e >= size {
                    e = size - 1;
                }
                e - i + 1
            };
            HttpRange {
                start: i as u64,
                length: length as u64,
            }
        };
        ranges.push(r);
    }
    if no_overlap && ranges.is_empty() {
        return Err(ERR_NO_OVERLAP);
    }
    Ok(ranges)
}

/// Returns the first entity tag of `s` and the rest (Go scanETag).
fn scan_etag(s: &str) -> Option<(&str, &str)> {
    let s = trim(s);
    let start = if s.starts_with("W/") { 2 } else { 0 };
    let b = s.as_bytes();
    if b.len() < start + 2 || b[start] != b'"' {
        return None;
    }
    for (i, &c) in b.iter().enumerate().skip(start + 1) {
        match c {
            b'"' => return Some((&s[..i + 1], &s[i + 1..])),
            0x21 | 0x23..=0x7e | 0x80..=0xff => {}
            _ => return None,
        }
    }
    None
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Cond {
    None,
    True,
    False,
}

fn header_str<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// Strong comparison: both strong and equal.
fn etag_strong_match(a: &str, b: &str) -> bool {
    a == b && !a.is_empty() && a.starts_with('"')
}

/// Weak comparison: equal ignoring a `W/` prefix.
fn etag_weak_match(a: &str, b: &str) -> bool {
    a.trim_start_matches("W/") == b.trim_start_matches("W/")
}

/// If-Match against the response's ETag (none: only `*` matches).
fn check_if_match(req: &HeaderMap, etag: Option<&str>) -> Cond {
    let mut im = header_str(req, "if-match");
    if im.is_empty() {
        return Cond::None;
    }
    loop {
        im = trim(im);
        if im.is_empty() {
            break;
        }
        if let Some(r) = im.strip_prefix(',') {
            im = r;
            continue;
        }
        if im.starts_with('*') {
            return Cond::True;
        }
        match scan_etag(im) {
            Some((t, rest)) => {
                if etag.is_some_and(|e| etag_strong_match(t, e)) {
                    return Cond::True;
                }
                im = rest;
            }
            None => break,
        }
    }
    Cond::False
}

fn check_if_unmodified_since(req: &HeaderMap, modtime: Option<i64>) -> Cond {
    let ius = header_str(req, "if-unmodified-since");
    let (false, Some(m)) = (ius.is_empty(), modtime) else {
        return Cond::None;
    };
    match parse_http_date(ius) {
        None => Cond::None,
        Some(t) if m <= t => Cond::True,
        Some(_) => Cond::False,
    }
}

fn check_if_none_match(req: &HeaderMap, etag: Option<&str>) -> Cond {
    let mut buf = header_str(req, "if-none-match");
    if buf.is_empty() {
        return Cond::None;
    }
    loop {
        buf = trim(buf);
        if buf.is_empty() {
            break;
        }
        if let Some(r) = buf.strip_prefix(',') {
            buf = r;
            continue;
        }
        if buf.starts_with('*') {
            return Cond::False;
        }
        match scan_etag(buf) {
            Some((t, rest)) => {
                if etag.is_some_and(|e| etag_weak_match(t, e)) {
                    return Cond::False;
                }
                buf = rest;
            }
            None => break,
        }
    }
    Cond::True
}

fn is_get_or_head(m: &Method) -> bool {
    m == Method::GET || m == Method::HEAD
}

fn check_if_modified_since(method: &Method, req: &HeaderMap, modtime: Option<i64>) -> Cond {
    if !is_get_or_head(method) {
        return Cond::None;
    }
    let ims = header_str(req, "if-modified-since");
    let (false, Some(m)) = (ims.is_empty(), modtime) else {
        return Cond::None;
    };
    match parse_http_date(ims) {
        None => Cond::None,
        Some(t) if m <= t => Cond::False,
        Some(_) => Cond::True,
    }
}

fn check_if_range(
    method: &Method,
    req: &HeaderMap,
    modtime: Option<i64>,
    etag: Option<&str>,
) -> Cond {
    if !is_get_or_head(method) {
        return Cond::None;
    }
    let ir = header_str(req, "if-range");
    if ir.is_empty() {
        return Cond::None;
    }
    if let Some((t, _)) = scan_etag(ir) {
        return match etag {
            Some(e) if etag_strong_match(t, e) => Cond::True,
            _ => Cond::False,
        };
    }
    let Some(m) = modtime else { return Cond::False };
    match parse_http_date(ir) {
        Some(t) if t == m => Cond::True,
        _ => Cond::False,
    }
}

fn not_modified(mut h: HeaderMap) -> Resp {
    h.remove(header::CONTENT_TYPE);
    h.remove(header::CONTENT_LENGTH);
    h.remove(header::CONTENT_ENCODING);
    response(StatusCode::NOT_MODIFIED, h, Body::empty())
}

/// Serves `src` (`size` bytes, named `name` for the Content-Type) with the
/// headers already in `h` (Go ServeContent). `modtime` is Unix seconds, or
/// None for "unknown" (no Last-Modified).
pub async fn serve_content(
    method: &Method,
    req: &HeaderMap,
    mut h: HeaderMap,
    name: &str,
    modtime: Option<i64>,
    size: u64,
    src: Source,
) -> Resp {
    if let Some(m) = modtime {
        set(&mut h, header::LAST_MODIFIED, &http_date(m));
    }
    // Preconditions (against the ETag the caller put in `h`, as Go does).
    let etag = h
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let etag = etag.as_deref();
    let mut ch = check_if_match(req, etag);
    if ch == Cond::None {
        ch = check_if_unmodified_since(req, modtime);
    }
    if ch == Cond::False {
        return response(StatusCode::PRECONDITION_FAILED, h, Body::empty());
    }
    match check_if_none_match(req, etag) {
        Cond::False if is_get_or_head(method) => return not_modified(h),
        Cond::False => return response(StatusCode::PRECONDITION_FAILED, h, Body::empty()),
        Cond::None if check_if_modified_since(method, req, modtime) == Cond::False => {
            return not_modified(h);
        }
        _ => {}
    }
    let mut range_req = header_str(req, "range");
    if !range_req.is_empty() && check_if_range(method, req, modtime, etag) == Cond::False {
        range_req = "";
    }

    if !h.contains_key(header::CONTENT_TYPE) {
        set(
            &mut h,
            header::CONTENT_TYPE,
            mime_by_ext(path_ext(name)).unwrap_or("application/octet-stream"),
        );
    }

    let mut ranges = match parse_range(range_req, size) {
        Ok(r) => r,
        Err(e) => {
            if e == ERR_NO_OVERLAP {
                set(&mut h, header::CONTENT_RANGE, &format!("bytes */{size}"));
            }
            return http_error_with(h, StatusCode::RANGE_NOT_SATISFIABLE, e);
        }
    };
    if ranges.iter().map(|r| r.length).sum::<u64>() > size {
        // The total of all ranges is larger than the content: send it all.
        ranges.clear();
    }
    let mut code = StatusCode::OK;
    let mut part = HttpRange {
        start: 0,
        length: size,
    };
    if let [ra] = ranges[..] {
        code = StatusCode::PARTIAL_CONTENT;
        set(&mut h, header::CONTENT_RANGE, &ra.content_range(size));
        part = ra;
    }
    set(&mut h, header::ACCEPT_RANGES, "bytes");
    if !h.contains_key(header::CONTENT_ENCODING) {
        set(&mut h, header::CONTENT_LENGTH, &part.length.to_string());
    }
    if method == Method::HEAD {
        return response(code, h, Body::empty());
    }

    match src {
        Source::Mem(data) => {
            let b =
                Bytes::from_static(&data[part.start as usize..(part.start + part.length) as usize]);
            response(code, h, Body::Full(Some(b)))
        }
        Source::File(f) => {
            let (tx, rx) = mpsc::channel::<Bytes>(2);
            tokio::spawn(stream_file(f, part, tx));
            response(code, h, Body::Chan(rx))
        }
        Source::Lazy(make) => response(code, h, make(part)),
    }
}

async fn stream_file(mut f: tokio::fs::File, r: HttpRange, tx: mpsc::Sender<Bytes>) {
    if f.seek(SeekFrom::Start(r.start)).await.is_err() {
        return;
    }
    let mut left = r.length;
    while left > 0 {
        let mut buf = vec![0u8; (64 << 10).min(left as usize)];
        let n = match f.read(&mut buf).await {
            Ok(0) | Err(_) => return, // truncated: the client sees a short body
            Ok(n) => n,
        };
        buf.truncate(n);
        left -= n as u64;
        if tx.send(Bytes::from(buf)).await.is_err() {
            return;
        }
    }
}
