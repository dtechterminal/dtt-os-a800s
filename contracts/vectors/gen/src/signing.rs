//! Request signing vectors (docs/API.md §4).

use crate::prim::{hex, hmac_sha256, sha256, test_hex};
use serde_json::{Map, Value, json};

pub const SCHEME: &str = "DTT1-HMAC-SHA256";
const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

fn unreserved(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~')
}

fn pct_encode(b: &[u8]) -> String {
    let mut s = String::new();
    for &c in b {
        if unreserved(c) {
            s.push(c as char);
        } else {
            s.push_str(&format!("%{c:02X}"));
        }
    }
    s
}

fn pct_decode(s: &str, plus_is_space: bool) -> Result<Vec<u8>, &'static str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let pair = b.get(i + 1..i + 3).ok_or("invalid percent-encoding")?;
                let hx = std::str::from_utf8(pair).map_err(|_| "invalid percent-encoding")?;
                if !hx.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return Err("invalid percent-encoding");
                }
                out.push(u8::from_str_radix(hx, 16).map_err(|_| "invalid percent-encoding")?);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c); // raw UTF-8 bytes pass through and get encoded
                i += 1;
            }
        }
    }
    Ok(out)
}

pub fn canonical_path(raw: &str) -> Result<String, &'static str> {
    let Some(rest) = raw.strip_prefix('/') else {
        return Err("path must start with /");
    };
    if rest.is_empty() {
        return Ok("/".into());
    }
    let mut out = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() {
            return Err("empty path segment");
        }
        let dec = pct_decode(seg, false)?;
        if dec == b"." || dec == b".." {
            return Err("dot segment");
        }
        out.push(pct_encode(&dec));
    }
    Ok(format!("/{}", out.join("/")))
}

pub fn canonical_query(raw: &str) -> Result<String, &'static str> {
    let mut pairs = Vec::new();
    for piece in raw.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = piece.split_once('=').unwrap_or((piece, ""));
        pairs.push((
            pct_encode(&pct_decode(name, true)?),
            pct_encode(&pct_decode(value, true)?),
        ));
    }
    pairs.sort();
    Ok(pairs
        .iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("&"))
}

pub struct Signed<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub body_sha: &'a str,
    pub kid: &'a str,
    pub epoch: &'a str,
    pub ts: i64,
    pub nonce: &'a str,
}

pub fn canonical_string(r: &Signed) -> Result<String, &'static str> {
    if !METHODS.contains(&r.method) {
        return Err("method");
    }
    Ok([
        SCHEME.to_string(),
        r.method.to_string(),
        canonical_path(r.path)?,
        canonical_query(r.query)?,
        r.body_sha.to_string(),
        r.kid.to_string(),
        r.epoch.to_string(),
        r.ts.to_string(),
        r.nonce.to_string(),
    ]
    .join("\n"))
}

pub fn vectors() -> Value {
    let key = sha256(b"dtt test phone key 1");
    let kid = test_hex("kid-1", 8);
    let epoch = test_hex("epoch-1", 8);
    let empty_sha = hex(&sha256(b""));
    let ts: i64 = 1_797_584_400; // 2026-12-18T09:00:00Z, in camera time
    let mut cases: Vec<Value> = Vec::new();

    let mut add = |name: &str,
                   method: &str,
                   path: &str,
                   query: &str,
                   body: &[u8],
                   note: Option<&str>,
                   n: i64| {
        let nonce = test_hex(&format!("nonce-{name}"), 16);
        let body_sha = hex(&sha256(body));
        let req = Signed {
            method,
            path,
            query,
            body_sha: &body_sha,
            kid: &kid,
            epoch: &epoch,
            ts: ts + n,
            nonce: &nonce,
        };
        let cs = canonical_string(&req).expect("valid case");
        let sig = hex(&hmac_sha256(&key, cs.as_bytes()));
        let mut headers = Map::new();
        headers.insert("Dtt-Key-Id".into(), json!(kid));
        headers.insert("Dtt-Epoch".into(), json!(epoch));
        headers.insert("Dtt-Timestamp".into(), json!((ts + n).to_string()));
        headers.insert("Dtt-Nonce".into(), json!(nonce));
        headers.insert("Dtt-Signature".into(), json!(sig));
        if !body.is_empty() {
            headers.insert("Dtt-Content-SHA256".into(), json!(body_sha));
        }
        let mut request = Map::new();
        request.insert("method".into(), json!(method));
        request.insert("raw_path".into(), json!(path));
        request.insert("raw_query".into(), json!(query));
        request.insert("body_hex".into(), json!(hex(body)));
        if let Ok(s) = std::str::from_utf8(body) {
            request.insert("body_utf8".into(), json!(s));
        }
        let mut c = Map::new();
        c.insert("name".into(), json!(name));
        if let Some(note) = note {
            c.insert("note".into(), json!(note));
        }
        c.insert("request".into(), Value::Object(request));
        c.insert(
            "expected".into(),
            json!({
                "canonical_path": canonical_path(path).unwrap(),
                "canonical_query": canonical_query(query).unwrap(),
                "body_sha256": body_sha,
                "canonical_string": cs,
                "signature": sig,
                "headers": headers,
            }),
        );
        cases.push(Value::Object(c));
    };

    add(
        "get_status",
        "GET",
        "/api/v1/status",
        "",
        b"",
        Some("No query, empty body."),
        0,
    );
    add(
        "files_query_sorted",
        "GET",
        "/api/v1/files",
        "limit=50&category=Event&camera=all",
        b"",
        Some("Parameters are sorted by encoded name."),
        1,
    );
    add(
        "query_encoding_and_repeats",
        "GET",
        "/api/v1/files",
        "b=2&a=z&a=%7e&A=1&c=hello+world&d=%c3%a9t%C3%A9&flag&&=x&e=a%2Bb",
        b"",
        Some(
            "'+' in a query is a space and becomes %20; %7e decodes to an unreserved '~'; lowercase \
             hex is re-encoded uppercase; a bare name gets an empty value; empty pieces are dropped; \
             an empty name is kept; repeated names sort by value; a literal plus must be sent as %2B.",
        ),
        2,
    );
    let delete_body = br#"{"paths":["Normal/Front/NO20261217-101500-000101F.mp4"]}"#;
    add(
        "post_json_body",
        "POST",
        "/api/v1/files/delete",
        "",
        delete_body,
        Some("Body hash covers the exact bytes sent."),
        3,
    );
    add(
        "post_empty_body",
        "POST",
        "/api/v1/actions/record_stop",
        "",
        b"",
        Some("Empty body: the empty-string SHA-256; Dtt-Content-SHA256 may be omitted."),
        4,
    );
    add(
        "unicode_path_raw",
        "GET",
        "/api/v1/test/\u{fc}n\u{ef}c\u{f8}d\u{e9}/\u{3a9}",
        "",
        b"",
        Some("Raw UTF-8 in the path is percent-encoded byte by byte."),
        5,
    );
    add(
        "unicode_path_lower_pct",
        "GET",
        "/api/v1/test/%c3%bcn%c3%afc%c3%b8d%c3%a9/%ce%a9",
        "",
        b"",
        Some("Same canonical path as unicode_path_raw (different nonce)."),
        5,
    );
    add(
        "path_reserved_chars",
        "GET",
        "/api/v1/media/Normal/Front/a b+c%2Fd~e",
        "",
        b"",
        Some(
            "Space -> %20, '+' in a path is literal -> %2B, an encoded slash stays %2F inside its \
             segment, '~' stays.",
        ),
        6,
    );
    add(
        "events_websocket_resume",
        "GET",
        "/api/v1/events",
        &format!("stream={}&since=42", test_hex("stream-1", 8)),
        b"",
        Some("The WebSocket upgrade request is signed like any GET."),
        7,
    );
    let all_bytes: Vec<u8> = (0..=255u8).collect();
    add(
        "upload_chunk_binary",
        "PUT",
        &format!(
            "/api/v1/update/package/{}",
            hex(&sha256(b"example package"))
        ),
        "offset=0&size=256",
        &all_bytes,
        Some("Binary body; the chunk offset is in the signed query, not in a header."),
        8,
    );
    add(
        "patch_settings_utf8_body",
        "PATCH",
        "/api/v1/settings",
        "",
        "{\"values\":{\"camera_name\":\"Caf\u{e9} \u{2615}\"}}".as_bytes(),
        Some("Non-ASCII JSON body: hash the UTF-8 bytes."),
        9,
    );
    add(
        "delete_client",
        "DELETE",
        &format!("/api/v1/clients/{}", test_hex("kid-2", 8)),
        "",
        b"",
        None,
        10,
    );

    let mut rejects = Vec::new();
    for (name, method, path, query) in [
        ("dot_dot_segment", "GET", "/api/v1/../secret", ""),
        ("encoded_dot_segment", "GET", "/api/v1/%2e%2e/secret", ""),
        ("double_slash", "GET", "/api/v1//status", ""),
        ("trailing_slash", "GET", "/api/v1/status/", ""),
        ("bad_percent_path", "GET", "/api/v1/%zz", ""),
        ("bad_percent_query", "GET", "/api/v1/files", "a=%g1"),
        ("truncated_percent", "GET", "/api/v1/files", "a=%4"),
        ("lowercase_method", "get", "/api/v1/status", ""),
        ("relative_path", "GET", "api/v1/status", ""),
    ] {
        let zero = "0".repeat(32);
        let r = Signed {
            method,
            path,
            query,
            body_sha: &empty_sha,
            kid: &kid,
            epoch: &epoch,
            ts,
            nonce: &zero,
        };
        assert!(canonical_string(&r).is_err(), "expected reject: {name}");
        rejects.push(
            json!({"name": name, "method": method, "raw_path": path, "raw_query": query,
                            "expected_error": "bad_request"}),
        );
    }

    let good_headers = cases[0]["expected"]["headers"].clone();
    let good_sig = cases[0]["expected"]["signature"]
        .as_str()
        .unwrap()
        .to_string();
    let flipped = format!(
        "{}{}",
        &good_sig[..63],
        if good_sig.ends_with('0') { "1" } else { "0" }
    );
    let with_sig = |s: &str| {
        let mut h = good_headers.clone();
        h["Dtt-Signature"] = json!(s);
        h
    };
    let mut mismatch_req = cases[3]["request"].clone();
    mismatch_req["body_hex"] = json!(hex(b"{}"));
    mismatch_req["body_utf8"] = json!("{}");
    let verify = vec![
        json!({"name": "valid", "headers": good_headers, "request": cases[0]["request"], "expected": "ok"}),
        json!({"name": "wrong_signature", "request": cases[0]["request"], "headers": with_sig(&flipped),
               "expected_error": "bad_signature"}),
        json!({"name": "uppercase_hex_signature", "request": cases[0]["request"],
               "headers": with_sig(&good_sig.to_uppercase()), "expected_error": "bad_request",
               "note": "Header values are lowercase hex; anything else is malformed."}),
        json!({"name": "body_hash_mismatch", "request": mismatch_req,
               "headers": cases[3]["expected"]["headers"], "expected_error": "bad_signature",
               "note": "Dtt-Content-SHA256 does not match the bytes received."}),
    ];

    json!({
        "description": "Request signing, docs/API.md section 4. HMAC-SHA256 over the canonical string \
                        (lines joined by LF, no trailing LF). Header values are lowercase hex.",
        "scheme": SCHEME,
        "key_hex": hex(&key),
        "key_id": kid,
        "epoch": epoch,
        "empty_body_sha256": empty_sha,
        "cases": cases,
        "reject_cases": rejects,
        "verify_cases": verify,
    })
}
