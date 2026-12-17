//! nvconf output parsing and token validation.

use std::collections::BTreeMap;

/// Normalises `nvconf get` output, which may be either the bare value or
/// "key=value;;" (last line only).
pub fn parse_nv_get(key: &str, out: &str) -> String {
    let mut v = out.trim();
    if let Some(i) = v.rfind('\n') {
        v = v[i + 1..].trim();
    }
    let prefix = format!("{key}=");
    let v = v.strip_prefix(prefix.as_str()).unwrap_or(v);
    v.strip_suffix(";;").unwrap_or(v).to_string()
}

/// A key or value that is safe to pass to nvconf and to the FIFO.
pub fn valid_nv_token(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    !s.chars()
        .any(|c| c < '\x20' || c == '\x7f' || c == ';' || c == '\n' || c == '=')
}

/// Parses the nvconf store format: a small binary header followed by
/// "key=value;;\n" lines.
pub fn parse_nv_dump(b: &[u8]) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in b.split(|&c| c == b'\n') {
        let end = line
            .iter()
            .rposition(|&c| c != b'\r' && c != 0)
            .map_or(0, |i| i + 1);
        let s = String::from_utf8_lossy(&line[..end]);
        let Some(s) = s.strip_suffix(";;") else {
            continue;
        };
        let Some((k, v)) = s.split_once('=') else {
            continue;
        };
        if !valid_nv_token(k) {
            continue;
        }
        m.insert(k.to_string(), v.to_string());
    }
    m
}
