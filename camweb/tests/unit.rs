//! File, settings-store and parsing rules (ports of the Go TestConfigTxtUpdate,
//! TestResolveMediaPath, TestNvParsing, TestStageFirmware,
//! TestDeleteMediaRules and TestGPSParse), plus the contract vectors and the
//! pieces the Go version got from its standard library: Range parsing,
//! ServeMux routing, flag parsing and JSON encoding and decoding.

mod common;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::{Duration, SystemTime};

use camweb::cli;
use camweb::configtxt;
use camweb::device::nvconf::{parse_nv_dump, parse_nv_get, valid_nv_token};
use camweb::files::{delete_media, mp4_duration, resolve_media_path};
use camweb::firmware::{FW_MIN_SIZE, FW_NAME, stage_firmware};
use camweb::for_core::{clip_name, gps_log};
use camweb::gojson::{self, Field, Kind};
use camweb::gps::parse_gps_file;
use camweb::httputil::{
    Query, attachment_disposition, go_atoi, go_float, go_json, go_quote, mux_clean_path, path_clean,
};
use camweb::serve_content::{ERR_NO_OVERLAP, HttpRange, parse_range};
use camweb::sys::{civil_from_unix, days_from_civil, http_date, parse_http_date};
use common::TempDir;

#[test]
fn config_txt_update() {
    let input = "wifi_mode=STA # STA/AP/OFF\n# comment line\nwifi_ap_pass=12345678\ntelnet=1\nunknown_key=keep\n";
    let upd: BTreeMap<String, String> = [("wifi_mode", "AP"), ("telnet", ""), ("ftpd", "0")]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let out = configtxt::update(input, &upd).expect("update");
    assert_eq!(
        out,
        "wifi_mode=AP # STA/AP/OFF\n# comment line\nwifi_ap_pass=12345678\nunknown_key=keep\nftpd=0\n"
    );
    let bad: BTreeMap<String, String> =
        [("wifi_mode".to_string(), "AP\nreboot=1".to_string())].into();
    assert!(
        configtxt::update(input, &bad).is_err(),
        "newline in value accepted"
    );
    let bad: BTreeMap<String, String> = [("Bad Key".to_string(), "x".to_string())].into();
    assert!(
        configtxt::update(input, &bad).is_err(),
        "invalid key accepted"
    );
}

#[test]
fn config_txt_details() {
    // CRLF input, duplicates dropped, new known keys in form order, unknown last.
    let input = "telnet=1\r\ntelnet=0\r\nx_custom=1 #c\r\n";
    let upd: BTreeMap<String, String> = [
        ("telnet", "1"),
        ("zz_new", "5"),
        ("wifi_mode", "AP"),
        ("timezone", "3"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let out = configtxt::update(input, &upd).expect("update");
    assert_eq!(
        out,
        "telnet=1\nx_custom=1 #c\nwifi_mode=AP\ntimezone=3\nzz_new=5\n"
    );
    // Empty file: Go's split keeps one empty line.
    let one: BTreeMap<String, String> = [("ftpd".to_string(), "1".to_string())].into();
    assert_eq!(configtxt::update("", &one).expect("update"), "\nftpd=1\n");
    let v = configtxt::values(&configtxt::parse("a=1\n a = 2 # x\nBad=3\n"));
    assert_eq!(v.get("a").map(String::as_str), Some("2"));
    assert!(!v.contains_key("Bad"));
    assert!(configtxt::valid_key(&"a".repeat(41)) && !configtxt::valid_key(&"a".repeat(42)));
}

#[test]
fn config_write_atomic() {
    let d = TempDir::new();
    let p = d.path().join("config.txt");
    configtxt::write_file_atomic(&p, b"a=1\n").expect("write");
    configtxt::write_file_atomic(&p, b"a=2\n").expect("rewrite");
    assert_eq!(std::fs::read_to_string(&p).expect("read"), "a=2\n");
    assert!(!d.path().join(".camweb-config.txt.tmp").exists());
}

#[test]
fn resolve_media_path_rules() {
    let sd = std::path::Path::new("/mnt/mmc");
    for p in [
        "Normal/Front/NO20261217-101500-000101F.mp4",
        "Event/.s_Front/EV1.mp4",
        "Photo/Back/PH1.jpg",
        "GPSData000001.txt",
    ] {
        assert!(resolve_media_path(sd, p).is_ok(), "{p} rejected");
    }
    for p in [
        "../etc/passwd",
        "Normal/Front/../../config.txt",
        "config.txt",
        "FW_DR2800.bin",
        "autorun_camweb.sh",
        "Normal/Other/x.mp4",
        "Normal/Front/x.sh",
        "Normal/Front/.hidden.mp4",
        "camweb/camweb",
        "",
        "Normal/Front/a..b.mp4",
        "GPSData 1.txt",
    ] {
        assert!(resolve_media_path(sd, p).is_err(), "{p} accepted");
    }
    assert_eq!(
        resolve_media_path(sd, "/Normal//Front/./x.MP4").expect("ok"),
        std::path::Path::new("/mnt/mmc/Normal/Front/x.MP4")
    );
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
fn stage_firmware_rules() {
    let sd = TempDir::new();
    let mut img = b"#PackTime 20260204112820,spinand\n\n# File Partition: cis.es\n".to_vec();
    img.extend(std::iter::repeat_n(0xffu8, FW_MIN_SIZE as usize));
    let hdr = stage_firmware(sd.path(), &mut &img[..], Some(img.len() as u64)).expect("stage");
    assert_eq!(hdr, "#PackTime 20260204112820,spinand");
    let md = std::fs::metadata(sd.path().join(FW_NAME)).expect("staged file");
    assert_eq!(md.len(), img.len() as u64);
    assert!(
        !sd.path().join(format!(".{FW_NAME}")).exists(),
        "temp file left behind"
    );

    let junk = vec![b'x'; FW_MIN_SIZE as usize + 10];
    assert!(
        stage_firmware(sd.path(), &mut &junk[..], Some(junk.len() as u64)).is_err(),
        "non-firmware accepted"
    );
    let other = TempDir::new();
    let short = &img[..FW_MIN_SIZE as usize / 2];
    assert!(
        stage_firmware(other.path(), &mut &short[..], Some(img.len() as u64)).is_err(),
        "truncated upload accepted"
    );
    assert!(
        !other.path().join(format!(".{FW_NAME}")).exists(),
        "temp file left after failure"
    );
    // Size limits from Content-Length, before reading anything.
    let e = stage_firmware(other.path(), &mut &img[..], Some(1000)).unwrap_err();
    assert_eq!(e, "unexpected firmware size 1000 bytes");
    // Unknown length (chunked): the whole body is checked after the copy.
    assert!(stage_firmware(other.path(), &mut &img[..], None).is_ok());
    assert_eq!(
        stage_firmware(other.path(), &mut &b""[..], None).unwrap_err(),
        "EOF"
    );
}

#[test]
fn delete_media_rules() {
    let sd = TempDir::new();
    let p = sd.path();
    std::fs::create_dir_all(p.join("Normal/Front")).expect("mkdir");
    std::fs::create_dir_all(p.join("Normal/.s_Front")).expect("mkdir");
    let old = p.join("Normal/Front/NO20261217-101500-000101F.mp4");
    let sub = p.join("Normal/.s_Front/NO20261217-101500-000101F.mp4");
    let fresh = p.join("Normal/Front/NO20261217-101600-000102F.mp4");
    for f in [&old, &sub, &fresh] {
        std::fs::write(f, "x").expect("write");
    }
    let past = SystemTime::now() - Duration::from_secs(600);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .expect("open")
        .set_modified(past)
        .expect("set mtime");
    assert!(
        delete_media(
            p,
            "Normal/Front/NO20261217-101600-000102F.mp4",
            true,
            SystemTime::now()
        )
        .is_err(),
        "deleted a file that is still recording"
    );
    assert!(
        delete_media(
            p,
            "Normal/.s_Front/NO20261217-101500-000101F.mp4",
            false,
            SystemTime::now()
        )
        .is_err(),
        "deleted a preview file directly"
    );
    delete_media(
        p,
        "Normal/Front/NO20261217-101500-000101F.mp4",
        true,
        SystemTime::now(),
    )
    .expect("delete old");
    assert!(!sub.exists(), "preview companion not removed");
    // Not recording: fresh files may go; 89 s old while recording may not.
    let e = delete_media(
        p,
        "Normal/Front/NO20261217-101600-000102F.mp4",
        true,
        SystemTime::now() + Duration::from_secs(89),
    );
    assert_eq!(e.unwrap_err(), "file is still being recorded");
    delete_media(
        p,
        "Normal/Front/NO20261217-101600-000102F.mp4",
        false,
        SystemTime::now(),
    )
    .expect("delete fresh");
    assert!(
        delete_media(p, "GPSData000001.txt", false, SystemTime::now())
            .unwrap_err()
            .contains("only recordings")
    );
}

#[test]
fn gps_parse() {
    let d = TempDir::new();
    let f = d.path().join("GPSData000001.txt");
    std::fs::write(
        &f,
        "$V02\n1766000000,A,52.520000,13.405000,40,45,0.00,0.00,0.00,x.mp4,0,0,0\n1766000001,V,0,0,0,0,0,0,0,x,0,0,0\n1766000002,A,5231.2000,01324.3000,41,46,0,0,0,x,0,0,0\n",
    )
    .expect("write");
    let pts = parse_gps_file(&f, 0).expect("parse");
    assert_eq!(pts.len(), 2);
    assert!(
        (52.51..=52.53).contains(&pts[1].lat) && (13.40..=13.41).contains(&pts[1].lon),
        "NMEA conversion: {:?}",
        pts[1]
    );
}

#[test]
fn gps_downsample_keeps_last() {
    let pts: Vec<gps_log::GpsPoint> = (0..10_001)
        .map(|i| gps_log::GpsPoint {
            t: i,
            lat: 1.0,
            lon: 1.0,
            speed: 0.0,
            heading: 0.0,
        })
        .collect();
    let out = gps_log::downsample(pts, 5000);
    assert_eq!(out.len(), 5000);
    assert_eq!(out[0].t, 0);
    assert_eq!(out[1].t, 2);
    assert_eq!(out[4999].t, 10_000);
}

fn vectors(name: &str) -> serde_json::Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../contracts/vectors")
        .join(name);
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .expect("json")
}

/// contracts/vectors/clip_names.json, `camweb_today` cases.
#[test]
fn vectors_clip_names() {
    let v = vectors("clip_names.json");
    let cases = v["parse"].as_array().expect("parse cases");
    assert!(!cases.is_empty());
    for c in cases {
        let name = c["name"].as_str().expect("name");
        let today = &c["camweb_today"];
        let m = clip_name::parse(name).is_some();
        assert_eq!(
            m,
            today["regex_match"].as_bool().expect("regex_match"),
            "{name}"
        );
        assert_eq!(
            clip_name::name_time(name),
            today["time"].as_str().unwrap_or(""),
            "{name}"
        );
    }
}

/// contracts/vectors/gps_lines.json, `camweb_today` cases.
#[test]
fn vectors_gps_lines() {
    let v = vectors("gps_lines.json");
    let tol = v["float_tolerance"].as_f64().unwrap_or(1e-9);
    for c in v["cases"].as_array().expect("cases") {
        let line = c["line"].as_str().expect("line");
        let today = &c["camweb_today"];
        let got = gps_log::parse_line(line);
        assert_eq!(
            got.is_some(),
            today["accepted"].as_bool().expect("accepted"),
            "{line}"
        );
        if let Some(p) = got {
            assert_eq!(p.t, today["t"].as_i64().expect("t"), "{line}");
            for (g, k) in [
                (p.lat, "lat"),
                (p.lon, "lon"),
                (p.speed, "speed"),
                (p.heading, "heading"),
            ] {
                let w = today[k].as_f64().expect(k);
                assert!((g - w).abs() <= tol, "{line}: {k} {g} != {w}");
            }
        }
    }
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
    assert!(
        u.starts_with(
            "Usage of camweb:\n  -listen string\n    \tHTTP listen address (default \":8080\")\n"
        ),
        "{u}"
    );
}

/// Request-body decoding against `tests/data/go_json_decode.json`: what the
/// Go binary's json.Decoder returned for the same bodies and structs.
#[test]
fn go_json_decode_vectors() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/go_json_decode.json");
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(p).expect("read")).expect("json");
    let cases = doc["cases"].as_array().expect("cases");
    assert!(cases.len() > 200);
    let tm = ["Year", "Month", "Day", "Hour", "Minute", "Second"].map(|n| (n, Kind::Int));
    for c in cases {
        let (go_type, fields): (&str, &[(&'static str, Kind)]) = match c["t"].as_str().expect("t") {
            "nv" => (
                "struct { Type int; Key string; Value string }",
                &[
                    ("Type", Kind::Int),
                    ("Key", Kind::Str),
                    ("Value", Kind::Str),
                ],
            ),
            "del" => ("struct { Paths []string }", &[("Paths", Kind::StrList)]),
            "cfg" => (
                "struct { Values map[string]string; Raw *string }",
                &[("Values", Kind::StrMap), ("Raw", Kind::OptStr)],
            ),
            "tm" => (
                "struct { Year int; Month int; Day int; Hour int; Minute int; Second int }",
                &tm,
            ),
            "set" => (
                "struct { Prop string; Value string }",
                &[("Prop", Kind::Str), ("Value", Kind::Str)],
            ),
            "act" => ("struct { Action string }", &[("Action", Kind::Str)]),
            t => panic!("type {t}"),
        };
        let input: Vec<u8> = if let Some(s) = c["in"].as_str() {
            s.as_bytes().to_vec()
        } else if let Some(h) = c["hex"].as_str() {
            (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&h[i..i + 2], 16).expect("hex"))
                .collect()
        } else {
            let runs = c["repeat"].as_array().expect("repeat");
            runs.iter()
                .flat_map(|r| {
                    r[0].as_str()
                        .expect("unit")
                        .repeat(r[1].as_u64().expect("n") as usize)
                        .into_bytes()
                })
                .collect()
        };
        let got = gojson::decode(&input, go_type, fields);
        let shown = String::from_utf8_lossy(&input[..input.len().min(60)]).into_owned();
        if let Some(want) = c["err"].as_str() {
            assert_eq!(
                got.as_ref().err().map(String::as_str),
                Some(want),
                "input {shown:?}"
            );
            continue;
        }
        let got = got.unwrap_or_else(|e| panic!("input {shown:?}: unexpected error {e}"));
        for (name, f) in got.fields() {
            let want = &c["val"][*name];
            let ok = match f {
                Field::Str(s) => want.as_str() == Some(s.as_str()),
                Field::Int(v) => want.as_i64() == Some(*v),
                Field::OptStr(s) => want.as_str() == s.as_deref(),
                Field::StrList(l) => {
                    want.as_array().map_or(Vec::new(), |a| {
                        a.iter()
                            .map(|v| v.as_str().unwrap_or("").to_string())
                            .collect::<Vec<_>>()
                    }) == *l
                }
                Field::StrMap(m) => {
                    let w = want.as_object().map(|o| {
                        o.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                            .collect::<BTreeMap<_, _>>()
                    });
                    w == *m
                }
            };
            assert!(ok, "input {shown:?}: field {name} = {f:?}, Go {want}");
        }
    }
}
