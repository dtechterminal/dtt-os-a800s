//! Clip-name vectors (docs/CONTRACTS.md; Go camweb files.go is the reference for today).

use serde_json::{Value, json};

/// Go camweb `fileNameRe`, verbatim (RE2 `\d` is ASCII-only). Documentation only: the
/// matchers below implement it and the v1 variant by hand.
pub const CAMWEB_CLIP_RE: &str = r"^([A-Z]{2})(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})-(\d{6})([A-Z])\.(mp4|MP4|jpg|JPG|ts|TS)$";
pub const V1_CLIP_RE: &str = r"^([A-Z]{2})([0-9]{4})([0-9]{2})([0-9]{2})-([0-9]{2})([0-9]{2})([0-9]{2})-([0-9]{6})([FB])\.(mp4|MP4|jpg|JPG|ts|TS)$";
const EXTS: [&str; 6] = ["mp4", "MP4", "jpg", "JPG", "ts", "TS"];

pub const TYPE_CATEGORY: [(&str, &str); 6] = [
    ("NO", "Normal"),
    ("EV", "Event"),
    ("MK", "Event"),
    ("PA", "Parking"),
    ("TL", "Lapse"),
    ("PH", "Photo"),
];

fn category(t: &str) -> Option<&'static str> {
    TYPE_CATEGORY.iter().find(|(k, _)| *k == t).map(|(_, v)| *v)
}

/// Fields of a syntactically matching name.
struct Parts<'a> {
    typ: &'a str,
    ymd: [&'a str; 3],
    hms: [&'a str; 3],
    index: &'a str,
    camera: u8,
    ext: &'a str,
}

/// Matches the shape of the regexes; `camera_ok` decides which camera letters are allowed.
fn shape(name: &str, camera_ok: fn(u8) -> bool) -> Option<Parts<'_>> {
    let b = name.as_bytes();
    // TT YYYYMMDD - HHMMSS - NNNNNN C . ext
    if b.len() < 27 || !name.is_char_boundary(26) {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    let ok = b[0].is_ascii_uppercase()
        && b[1].is_ascii_uppercase()
        && digits(2..10)
        && b[10] == b'-'
        && digits(11..17)
        && b[17] == b'-'
        && digits(18..24)
        && camera_ok(b[24])
        && b[25] == b'.'
        && EXTS.contains(&&name[26..]);
    ok.then(|| Parts {
        typ: &name[0..2],
        ymd: [&name[2..6], &name[6..8], &name[8..10]],
        hms: [&name[11..13], &name[13..15], &name[15..17]],
        index: &name[18..24],
        camera: b[24],
        ext: &name[26..],
    })
}

fn valid_datetime(y: u32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> bool {
    let leap = (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400);
    let dim = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    y >= 1 && (1..=dim).contains(&d) && h < 24 && mi < 60 && s < 60
}

fn num(s: &str) -> u32 {
    s.parse().expect("ASCII digits")
}

pub fn camweb_parse(name: &str) -> Value {
    match shape(name, |c| c.is_ascii_uppercase()) {
        None => json!({"regex_match": false, "time": ""}),
        Some(p) => json!({"regex_match": true, "time": format!("{}-{}-{}T{}:{}:{}",
            p.ymd[0], p.ymd[1], p.ymd[2], p.hms[0], p.hms[1], p.hms[2])}),
    }
}

pub fn v1_parse(name: &str) -> Value {
    let Some(p) = shape(name, |c| c == b'F' || c == b'B') else {
        return json!({"valid": false, "error": "syntax"});
    };
    let [y, mo, d] = p.ymd.map(num);
    let [h, mi, s] = p.hms.map(num);
    if !valid_datetime(y, mo, d, h, mi, s) {
        return json!({"valid": false, "error": "date"});
    }
    let cat = category(p.typ);
    let base = &name[..24];
    json!({
        "valid": true,
        "type": p.typ,
        "category": cat,
        "local_time": format!("{}-{}-{}T{}:{}:{}", p.ymd[0], p.ymd[1], p.ymd[2], p.hms[0], p.hms[1], p.hms[2]),
        "index": num(p.index),
        "camera": if p.camera == b'F' { "front" } else { "rear" },
        "ext": p.ext,
        "clip_id": cat.map(|c| format!("{c}/{base}")),
    })
}

pub fn v1_format(p: &Value) -> Result<String, &'static str> {
    let t = p["type"].as_str().unwrap_or("");
    if !(t.len() == 2 && t.bytes().all(|c| c.is_ascii_uppercase())) {
        return Err("type");
    }
    let idx = p["index"]
        .as_i64()
        .filter(|i| (0..=999_999).contains(i))
        .ok_or("index")?;
    let letter = match p["camera"].as_str() {
        Some("front") => 'F',
        Some("rear") => 'B',
        _ => return Err("camera"),
    };
    let ext = p["ext"]
        .as_str()
        .filter(|e| EXTS.contains(e))
        .ok_or("ext")?;
    let lt = p["local_time"].as_str().unwrap_or("");
    let b = lt.as_bytes();
    let shape_ok = b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            _ => c.is_ascii_digit(),
        });
    if !shape_ok {
        return Err("local_time");
    }
    let f = |r: std::ops::Range<usize>| num(&lt[r]);
    let (y, mo, d, h, mi, s) = (f(0..4), f(5..7), f(8..10), f(11..13), f(14..16), f(17..19));
    if !(1000..=9999).contains(&y) || !valid_datetime(y, mo, d, h, mi, s) {
        return Err("local_time");
    }
    Ok(format!(
        "{t}{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{idx:06}{letter}.{ext}"
    ))
}

pub fn vectors() -> Value {
    let names: [(&str, &str); 25] = [
        (
            "NO20261217-101500-000101F.mp4",
            "CONTRACTS example, front loop clip",
        ),
        ("NO20261217-101500-000101B.mp4", "rear camera"),
        ("EV20261217-101642-000201F.mp4", "event clip"),
        ("PA20261216-223010-000301F.mp4", "parking clip"),
        ("TL20261216-230000-000401F.mp4", "time-lapse clip"),
        ("PH20261217-101530-000001F.jpg", "photo"),
        (
            "MK20261218-090012-000502F.mp4",
            "marked moment (proposed type code, docs/API.md)",
        ),
        ("NO20261217-101500-000101F.MP4", "uppercase extension"),
        ("NO20261217-101500-000101F.ts", "transport stream extension"),
        (
            "ZZ20261217-101500-000101F.mp4",
            "unknown type code: valid, category null",
        ),
        ("NO20240229-235959-999999F.mp4", "leap day, maximum index"),
        (
            "NO20261317-101500-000101F.mp4",
            "month 13: camweb regex accepts, v1 rejects",
        ),
        ("NO20250229-101500-000101F.mp4", "29 Feb in a non-leap year"),
        ("NO20261217-246000-000101F.mp4", "hour 24, minute 60"),
        (
            "NO20261217-101500-000101R.mp4",
            "camera letter R: camweb accepts any A-Z, v1 only F/B",
        ),
        ("NO20261217-101500-000101f.mp4", "lowercase camera letter"),
        ("no20261217-101500-000101F.mp4", "lowercase type"),
        ("NO20261217-101500-00101F.mp4", "5-digit index"),
        ("NO20261217-101500-000101F.Mp4", "mixed-case extension"),
        ("NO20261217-101500-000101F.mov", "unsupported extension"),
        ("NO20261217-101500-000101F.mp4.tmp", "temporary suffix"),
        (".NO20261217-101500-000101F.mp4", "hidden file"),
        ("NO20261217101500-000101F.mp4", "missing dash"),
        (
            "NO\u{661}\u{660}261217-101500-000101F.mp4",
            "non-ASCII digits",
        ),
        ("", "empty"),
    ];
    let parse: Vec<Value> = names
        .iter()
        .map(|(n, note)| json!({"name": n, "note": note, "v1": v1_parse(n), "camweb_today": camweb_parse(n)}))
        .collect();

    let part = |t: &str, lt: &str, i: i64, c: &str, e: &str| json!({"type": t, "local_time": lt, "index": i, "camera": c, "ext": e});
    let ok = [
        part("NO", "2026-12-17T10:15:00", 101, "front", "mp4"),
        part("EV", "2026-12-17T10:16:42", 201, "rear", "mp4"),
        part("PH", "2026-01-02T03:04:05", 0, "front", "jpg"),
        part("MK", "2026-12-18T09:00:12", 999_999, "rear", "mp4"),
    ];
    let bad = [
        (
            part("NO", "2026-12-17T10:15:00", 1_000_000, "front", "mp4"),
            "index",
        ),
        (
            part("NO", "2026-12-17T10:15:00", -1, "front", "mp4"),
            "index",
        ),
        (part("no", "2026-12-17T10:15:00", 1, "front", "mp4"), "type"),
        (
            part("NO", "2026-12-17T10:15:00", 1, "side", "mp4"),
            "camera",
        ),
        (part("NO", "2026-12-17T10:15:00", 1, "front", "mov"), "ext"),
        (
            part("NO", "2026-02-30T10:15:00", 1, "front", "mp4"),
            "local_time",
        ),
        (
            part("NO", "2026-12-17 10:15:00", 1, "front", "mp4"),
            "local_time",
        ),
    ];
    let mut format = Vec::new();
    for p in ok {
        let name = v1_format(&p).expect("valid parts");
        assert_eq!(v1_parse(&name)["valid"], json!(true), "{name}");
        format.push(json!({"parts": p, "expected": name}));
    }
    for (p, err) in bad {
        assert_eq!(v1_format(&p), Err(err), "{p}");
        format.push(json!({"parts": p, "expected_error": err}));
    }

    let mut tc = serde_json::Map::new();
    for (k, v) in TYPE_CATEGORY {
        tc.insert(k.into(), json!(v));
    }
    json!({
        "description": "Clip names, format %2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s (docs/CONTRACTS.md). \
                        'v1' is the contract (core parser). 'camweb_today' is what Go camweb files.go \
                        does now: fileNameRe match and parseNameTime() output (\"\" when no match). \
                        clip_id = <category>/<name without camera letter and extension>; null when the \
                        type code is unknown (the listing then uses the folder).",
        "camweb_regex": CAMWEB_CLIP_RE,
        "v1_regex": V1_CLIP_RE,
        "type_category": tc,
        "parse": parse,
        "format": format,
    })
}

/// Syntactic v1 clip-name match (the `V1_CLIP_RE` shape, no calendar check), used by the GPS
/// parser for its clip column.
pub fn is_v1_clip(name: &str) -> bool {
    shape(name, |c| c == b'F' || c == b'B').is_some()
}
