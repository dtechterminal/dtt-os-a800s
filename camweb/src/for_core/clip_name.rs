//! Clip names: `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s`,
//! e.g. `NO20260204-112820-000123F.mp4` (docs/CONTRACTS.md).
//! Same as the Go regex
//! `^([A-Z]{2})(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})-(\d{6})([A-Z])\.(mp4|MP4|jpg|JPG|ts|TS)$`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipName<'a> {
    pub type_code: &'a str,
    pub year: &'a str,
    pub month: &'a str,
    pub day: &'a str,
    pub hour: &'a str,
    pub min: &'a str,
    pub sec: &'a str,
    pub index: &'a str,
    pub camera: char,
    pub ext: &'a str,
}

fn digits(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit())
}

pub fn parse(name: &str) -> Option<ClipName<'_>> {
    let b = name.as_bytes();
    // "NO" + 8 + "-" + 6 + "-" + 6 + letter + "." + ext(2..3)
    if !name.is_ascii() || b.len() < 28 {
        return None;
    }
    let ext = &name[26..];
    if !matches!(ext, "mp4" | "MP4" | "jpg" | "JPG" | "ts" | "TS") {
        return None;
    }
    let ok = b[0].is_ascii_uppercase()
        && b[1].is_ascii_uppercase()
        && digits(&name[2..10])
        && b[10] == b'-'
        && digits(&name[11..17])
        && b[17] == b'-'
        && digits(&name[18..24])
        && b[25] == b'.'
        && b[24].is_ascii_uppercase();
    if !ok {
        return None;
    }
    Some(ClipName {
        type_code: &name[0..2],
        year: &name[2..6],
        month: &name[6..8],
        day: &name[8..10],
        hour: &name[11..13],
        min: &name[13..15],
        sec: &name[15..17],
        index: &name[18..24],
        camera: char::from(b[24]),
        ext: &name[26..],
    })
}

/// "YYYY-MM-DDTHH:MM:SS" from the name, or "" when it doesn't match
/// (Go parseNameTime).
pub fn name_time(name: &str) -> String {
    match parse(name) {
        Some(c) => format!(
            "{}-{}-{}T{}:{}:{}",
            c.year, c.month, c.day, c.hour, c.min, c.sec
        ),
        None => String::new(),
    }
}
