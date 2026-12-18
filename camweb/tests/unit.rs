//! Parsing and storage rules: nvconf output, MP4 durations, the data
//! directory's atomic writes, Range parsing, HTTP dates, URL helpers and
//! flag parsing. Media names, GPS logs and the contract vectors are tested
//! in dtt-core, which camweb uses for them.

mod common;

use std::collections::BTreeMap;
use std::io::Write as _;

use camweb::cli;
use camweb::device::nvconf::{parse_nv_dump, parse_nv_get, valid_nv_token};
use camweb::files::mp4_duration;
use camweb::httputil::{
    Query, attachment_disposition, go_atoi, go_float, go_json, go_quote, mux_clean_path, path_clean,
};
use camweb::serve_content::{ERR_NO_OVERLAP, HttpRange, parse_range};
use camweb::sys::{civil_from_unix, days_from_civil, http_date, parse_http_date};
use camweb::v1::store::{Store, write_atomic};
use common::TempDir;

#[test]
fn data_dir_atomic_writes_and_modes() {
    use std::os::unix::fs::PermissionsExt as _;
    let d = TempDir::new();
    let dir = d.path().join("data");
    let st = Store::open(&dir).expect("open");
    let mode =
        |p: &std::path::Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    st.write_bytes("clients.json", b"{\"a\":1}").expect("write");
    st.write_bytes("clients.json", b"{\"a\":2}")
        .expect("rewrite");
    let v: Option<serde_json::Value> = st.read_json("clients.json").expect("read");
    assert_eq!(v, Some(serde_json::json!({"a": 2})));
    assert_eq!(mode(&dir.join("clients.json")), 0o600);
    let missing: Option<serde_json::Value> = st.read_json("nope.json").expect("missing");
    assert!(missing.is_none());
    let p = d.path().join("x.json");
    write_atomic(&p, b"1").expect("write");
    assert_eq!(mode(&p), 0o600);
    let left: Vec<_> = std::fs::read_dir(&dir)
        .expect("ls")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "clients.json")
        .collect();
    assert!(left.is_empty(), "temp files left: {left:?}");
}

#[test]
fn nv_parsing() {
    let mut raw = vec![0x78, 0x56, 0x34, 0x12, 0x40, 0, 0, 0, 0xf4, 8, 0, 0];
    raw.extend_from_slice(
        b"HDR\nCamera.Menu.GSensor=LEVEL4;;\nCamera.Menu.SpeedUnit=km/h;;\nbroken line\n",
    );
    let m = parse_nv_dump(&raw);
    assert_eq!(
        m.get("Camera.Menu.GSensor").map(String::as_str),
        Some("LEVEL4")
    );
    assert_eq!(
        m.get("Camera.Menu.SpeedUnit").map(String::as_str),
        Some("km/h")
    );
    assert_eq!(m.len(), 2, "{m:?}");
    assert_eq!(
        parse_nv_get("Camera.Menu.GSensor", "Camera.Menu.GSensor=LEVEL2;;\n"),
        "LEVEL2"
    );
    assert_eq!(parse_nv_get("Camera.Menu.GSensor", "LEVEL0\n"), "LEVEL0");
    assert_eq!(parse_nv_get("K", "noise\nK=V;;\r\n"), "V");
    // CR and NUL padding are trimmed; tokens with separators are rejected.
    assert_eq!(
        parse_nv_dump(b"a=b;;\r\0\0\n").get("a").map(String::as_str),
        Some("b")
    );
    for bad in ["", "a;b", "a=b", "a\nb", "a\x7fb", &"x".repeat(129)] {
        assert!(!valid_nv_token(bad), "{bad:?}");
    }
    assert!(valid_nv_token("Camera.Menu.GSensor"));
}

#[test]
fn mp4_duration_32_and_64_bit_boxes() {
    let d = TempDir::new();
    let bx = |typ: &[u8; 4], payload: &[u8]| -> Vec<u8> {
        let mut b = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(typ);
        b.extend_from_slice(payload);
        b
    };
    let big = |typ: &[u8; 4], payload: &[u8]| -> Vec<u8> {
        let mut b = 1u32.to_be_bytes().to_vec();
        b.extend_from_slice(typ);
        b.extend_from_slice(&((16 + payload.len()) as u64).to_be_bytes());
        b.extend_from_slice(payload);
        b
    };
    // mvhd v0: timescale 1000, duration 6040.
    let mut v0 = vec![0u8; 100];
    v0[12..16].copy_from_slice(&1000u32.to_be_bytes());
    v0[16..20].copy_from_slice(&6040u32.to_be_bytes());
    // mvhd v1: timescale 90000, 64-bit duration.
    let mut v1 = vec![0u8; 112];
    v1[0] = 1;
    v1[20..24].copy_from_slice(&90000u32.to_be_bytes());
    v1[24..32].copy_from_slice(&(90000u64 * 3600 * 2).to_be_bytes());
    let mdat = big(b"mdat", &[0u8; 64]);
    let cases: [(Vec<u8>, f64); 2] = [
        (
            [
                bx(b"ftyp", b"isom"),
                mdat.clone(),
                bx(b"moov", &bx(b"mvhd", &v0)),
            ]
            .concat(),
            6.04,
        ),
        (
            [
                bx(b"ftyp", b"isom"),
                big(b"moov", &[bx(b"free", b""), bx(b"mvhd", &v1)].concat()),
                mdat,
            ]
            .concat(),
            7200.0,
        ),
    ];
    for (i, (bytes, want)) in cases.iter().enumerate() {
        let f = d.path().join(format!("{i}.mp4"));
        std::fs::File::create(&f)
            .expect("create")
            .write_all(bytes)
            .expect("write");
        assert_eq!(mp4_duration(&f).expect("duration"), *want, "case {i}");
    }
    let f = d.path().join("bad.mp4");
    std::fs::write(
        &f,
        [
            bx(b"ftyp", b"isom"),
            3u32.to_be_bytes().to_vec(),
            b"moov".to_vec(),
        ]
        .concat(),
    )
    .expect("write");
    assert!(mp4_duration(&f).is_err(), "box smaller than its header");
}

#[test]
fn range_header_parsing() {
    let r = |s, l| HttpRange {
        start: s,
        length: l,
    };
    assert_eq!(parse_range("", 100), Ok(vec![]));
    assert_eq!(parse_range("bytes=0-99", 1000), Ok(vec![r(0, 100)]));
    assert_eq!(parse_range("bytes=100-", 1000), Ok(vec![r(100, 900)]));
    assert_eq!(parse_range("bytes=-100", 1000), Ok(vec![r(900, 100)]));
    assert_eq!(parse_range("bytes=-5000", 1000), Ok(vec![r(0, 1000)]));
    assert_eq!(parse_range("bytes=990-5000", 1000), Ok(vec![r(990, 10)]));
    assert_eq!(parse_range("bytes= 0-1 ", 1000), Ok(vec![r(0, 2)]));
    // More than one range (counted by commas) is ignored, as in the Go
    // binary (go 1.22 module: httpservecontentmaxranges=1).
    assert_eq!(parse_range("bytes= 0-1 , 5-6", 1000), Ok(vec![]));
    assert_eq!(parse_range("bytes=0-1,,", 1000), Ok(vec![]));
    assert_eq!(parse_range("bytes=x,y", 1000), Ok(vec![]));
    assert_eq!(parse_range("bytes=2000-", 1000), Err(ERR_NO_OVERLAP));
    assert_eq!(parse_range("bytes=0-1,2000-", 1000), Ok(vec![]));
    for bad in [
        "bits=0-1",
        "bytes=5-1",
        "bytes=x-1",
        "bytes=1",
        "bytes=--1",
        "bytes=-",
        "bytes=-1-2",
        "bytes=-0x1",
    ] {
        assert_eq!(parse_range(bad, 1000), Err("invalid range"), "{bad}");
    }
    assert_eq!(parse_range("bytes=0-", 0), Err(ERR_NO_OVERLAP));
}

#[test]
fn http_dates() {
    let t = days_from_civil(2026, 12, 17) * 86400 + 10 * 3600 + 15 * 60 + 7;
    assert_eq!(http_date(t), "Thu, 17 Dec 2026 10:15:07 GMT");
    assert_eq!(parse_http_date("Thu, 17 Dec 2026 10:15:07 GMT"), Some(t));
    assert_eq!(parse_http_date("Thursday, 17-Dec-26 10:15:07 GMT"), Some(t));
    assert_eq!(parse_http_date("Thu Dec 17 10:15:07 2026"), Some(t));
    assert_eq!(
        parse_http_date("Thu Dec  7 10:15:07 2026"),
        Some(t - 10 * 86400)
    );
    assert_eq!(parse_http_date("Thu, 31 Feb 2026 10:15:07 GMT"), None);
    assert_eq!(parse_http_date("yesterday"), None);
    let c = civil_from_unix(0);
    assert_eq!((c.year, c.month, c.day, c.weekday), (1970, 1, 1, 4));
    assert_eq!(
        civil_from_unix(days_from_civil(2024, 2, 29) * 86400).iso(),
        "2024-02-29T00:00:00"
    );
}

#[test]
fn go_compatible_encoding() {
    // HTML-sensitive characters escaped, floats in Go's shortest form.
    let mut m = BTreeMap::new();
    m.insert("a", serde_json::json!("<b>&\u{2028}"));
    m.insert("f", serde_json::json!(6.0));
    m.insert("g", serde_json::json!(52.519999999999996));
    m.insert("h", serde_json::json!(1e21));
    m.insert("i", serde_json::json!(1e-7));
    let s = String::from_utf8(go_json(&m)).expect("utf8");
    assert_eq!(
        s,
        "{\"a\":\"\\u003cb\\u003e\\u0026\\u2028\",\"f\":6,\"g\":52.519999999999996,\"h\":1e+21,\"i\":1e-7}\n"
    );
    assert_eq!(go_float(0.000001), "0.000001");
    assert_eq!(go_quote("a\"b\n\x01é"), "\"a\\\"b\\n\\x01é\"");
    assert_eq!(
        attachment_disposition("NO20261217-101500-000101F.mp4"),
        "attachment; filename=NO20261217-101500-000101F.mp4"
    );
    assert_eq!(
        attachment_disposition("a b.mp4"),
        "attachment; filename=\"a b.mp4\""
    );
    assert_eq!(
        attachment_disposition("é.mp4"),
        "attachment; filename*=utf-8''%C3%A9.mp4"
    );
}

#[test]
fn url_helpers() {
    assert_eq!(path_clean("/a/../../b//c/."), "/b/c");
    assert_eq!(path_clean(""), ".");
    assert_eq!(mux_clean_path("/a//b/"), "/a/b/");
    assert_eq!(mux_clean_path("/a/./b/.."), "/a");
    let q = Query::parse("a=1&a=2&b=x+y%21&c&bad=%zz&d;e=1");
    assert_eq!(
        (
            q.get("a"),
            q.get("b"),
            q.get("c"),
            q.get("bad"),
            q.get("d;e")
        ),
        ("1", "x y!", "", "", "")
    );
    assert_eq!(
        (
            go_atoi("12"),
            go_atoi("+3"),
            go_atoi("-4"),
            go_atoi("x"),
            go_atoi("")
        ),
        (12, 3, -4, 0, 0)
    );
    assert_eq!(go_atoi("99999999999999999999"), i64::MAX);
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[test]
fn cli_flags_like_go() {
    let Ok(c) = cli::parse(&args(&[
        "-listen",
        ":9000",
        "-sd=/x",
        "--mock",
        "-rtsp-control=false",
        "-max-viewers",
        "3",
        "-data",
        "/d",
        "-hotspot-ip=10.0.0.1",
        "-mock-phase1",
    ])) else {
        panic!("parse failed");
    };
    assert_eq!(
        (
            c.listen.as_str(),
            c.sd.as_str(),
            c.mock,
            c.rtsp_control,
            c.max_viewers
        ),
        (":9000", "/x", true, false, 3)
    );
    assert_eq!(
        (c.data.as_str(), c.hotspot_ip.as_str(), c.mock_phase1),
        ("/d", "10.0.0.1", true)
    );
    let Ok(d) = cli::parse(&[]) else {
        panic!("defaults")
    };
    assert_eq!(d, cli::Config::default());
    assert_eq!(
        (
            d.listen.as_str(),
            d.rtsp.as_str(),
            d.max_viewers,
            d.rtsp_control
        ),
        (":8080", "127.0.0.1:554", 2, true)
    );
    // Flags stop at the first non-flag argument.
    let Ok(e) = cli::parse(&args(&["-mock", "extra", "-listen", "x"])) else {
        panic!("parse")
    };
    assert_eq!(e.listen, ":8080");
    for bad in [
        &["-nope"][..],
        &["-listen"],
        &["-max-viewers", "x"],
        &["-mock=maybe"],
        &["-password", "x"],
    ] {
        assert!(
            matches!(cli::parse(&args(bad)), Err(cli::CliError::Bad(_))),
            "{bad:?}"
        );
    }
    assert!(matches!(
        cli::parse(&args(&["-h"])),
        Err(cli::CliError::Help)
    ));
    let u = cli::usage("camweb");
    assert!(u.starts_with("Usage of camweb:\n  -ctl string\n"), "{u}");
    assert!(
        u.contains("\n  -listen string\n    \tHTTP listen address (default \":8080\")\n"),
        "{u}"
    );
}

#[test]
fn builtin_voice_pack_path() {
    use std::path::PathBuf;
    assert_eq!(
        camweb::builtin_voice_path("console=ttyS0 dtt.slot=b rootwait"),
        PathBuf::from("/pkg/b/voice/en.dttvoice")
    );
    for cmdline in ["", "dtt.slot=c", "console=ttyS0"] {
        assert_eq!(
            camweb::builtin_voice_path(cmdline),
            PathBuf::from("/pkg/a/voice/en.dttvoice")
        );
    }
    let flags = |a: &[&str]| {
        let Ok(c) = cli::parse(&args(a)) else {
            panic!("parse {a:?}")
        };
        camweb::v1_config(&c).expect("config").voice_builtin
    };
    assert_eq!(flags(&["-mock"]), None);
    assert_eq!(
        flags(&["-mock", "-voice-builtin", "/x/en.dttvoice"]),
        Some(PathBuf::from("/x/en.dttvoice"))
    );
    assert!(flags(&[]).is_some_and(|p| p.ends_with("voice/en.dttvoice") && p.starts_with("/pkg")));
}

#[test]
fn features_flag_for_the_stock_camera() {
    let features = |a: &[&str]| {
        let Ok(c) = cli::parse(&args(a)) else {
            panic!("parse {a:?}")
        };
        camweb::v1_config(&c).map(|v| v.features)
    };
    // Default on the camera: the Phase 1 set, no voice.
    assert_eq!(
        features(&[]).expect("default"),
        camweb::v1::FEATURES_PHASE1.to_vec()
    );
    // The test kit's list: API order, duplicates and spaces dropped, settings and actions absent.
    assert_eq!(
        features(&[
            "-features",
            "voice, clients,time,gps,files,live,events,live"
        ])
        .expect("kit"),
        vec!["events", "live", "files", "gps", "time", "clients", "voice"]
    );
    // Features the stock camera cannot serve are refused, and so is an empty list.
    for bad in [
        "still",
        "network",
        "update",
        "incident",
        "voice,thumbs",
        "nope",
        ",",
    ] {
        let e = features(&["-features", bad]).expect_err(bad);
        assert!(e.starts_with("-features: "), "{bad}: {e}");
    }
    // Mock mode has its own switches.
    assert!(features(&["-mock", "-features", "voice"]).is_err());
    assert_eq!(
        camweb::features_from_flag("settings,actions").expect("ok"),
        vec!["settings", "actions"]
    );
}
