//! HTTP API against the mock camera (ports of the Go TestAPISettingsAndActions,
//! TestAPIFilesAndMedia, TestAPIAuth and TestAPILiveStream), plus the
//! behaviour Go's net/http provided: Range and conditional requests, HEAD,
//! static files, ServeMux redirects and 405s.

mod common;

use std::io::Read;

use camweb::device::Device as _;
use camweb::live::{LIVE_ERROR, LIVE_FRAG, LIVE_INIT, LIVE_KEY_FRAG, LIVE_META};
use common::{api, get, need_ffmpeg, open, request, test_server, test_server_with};
use serde_json::json;

const CLIP: &str = "/media/Normal/Front/NO20261217-101500-000101F.mp4";

#[test]
fn api_settings_and_actions() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    let a = ts.addr;
    let r = api(
        a,
        "POST",
        "/api/settings",
        Some(json!({"prop": "GSensor", "value": "LEVEL2"})),
        false,
    );
    assert_eq!(r.status, 403, "missing CSRF header");
    let r = api(
        a,
        "POST",
        "/api/settings",
        Some(json!({"prop": "GSensor", "value": "LEVEL2"})),
        true,
    );
    assert_eq!(
        (r.status, r.json()["ok"].clone()),
        (200, json!(true)),
        "{}",
        r.text()
    );
    assert_eq!(
        ts.mock.nv_get(0, "Camera.Menu.GSensor").expect("nv"),
        "LEVEL2"
    );
    let r = api(
        a,
        "POST",
        "/api/settings",
        Some(json!({"prop": "GSensor", "value": "LEVEL9; reboot"})),
        true,
    );
    assert_eq!(r.status, 400, "invalid value accepted");
    assert_eq!(r.json()["error"], "value \"LEVEL9; reboot\" not allowed");
    // Store key differs from the property for the microphone setting.
    api(
        a,
        "POST",
        "/api/settings",
        Some(json!({"prop": "ApkSetMic", "value": "ON"})),
        true,
    );
    assert_eq!(
        ts.mock.nv_get(0, "Camera.Menu.ApkGetMic").expect("nv"),
        "ON"
    );
    api(
        a,
        "POST",
        "/api/action",
        Some(json!({"action": "record_stop"})),
        true,
    );
    let log = ts.mock.fifo_log().unwrap_or_default().join("\n");
    for want in [
        "fifo: MenuSet GSensor=LEVEL2",
        "fifo: MenuSet ApkSetMic=ON",
        "fifo: rec 0",
    ] {
        assert!(log.contains(want), "fifo log missing {want:?}:\n{log}");
    }
    let r = get(a, "/api/settings");
    let vals = &r.json()["values"];
    assert_eq!(
        (vals["GSensor"].clone(), vals["ApkSetMic"].clone()),
        (json!("LEVEL2"), json!("ON")),
        "{vals}"
    );
    assert_eq!(r.json()["schema"].as_array().map(Vec::len), Some(27));
    // Go's JSON decoding matches field names case-insensitively.
    let r = api(
        a,
        "POST",
        "/api/settings",
        Some(json!({"Prop": "SpeedUnit", "VALUE": "mph"})),
        true,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let r = api(
        a,
        "POST",
        "/api/settings",
        Some(json!({"prop": "Nope", "value": "x"})),
        true,
    );
    assert_eq!(r.json()["error"], "unknown setting \"Nope\"");
    let r = api(
        a,
        "POST",
        "/api/action",
        Some(json!({"action": "explode"})),
        true,
    );
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (400, json!("unknown action \"explode\""))
    );
    let r = request(
        a,
        "POST",
        "/api/action",
        &[("X-Camweb", "1")],
        Some(b"{bad"),
    );
    assert_eq!(r.status, 400);
    let r = request(a, "POST", "/api/action", &[("X-Camweb", "1")], Some(b""));
    assert_eq!(r.json()["error"], "EOF");
}

#[test]
fn api_status_nvconf_time_config_gps() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    let a = ts.addr;
    let st = get(a, "/api/status");
    assert_eq!(st.header("content-type"), Some("application/json"));
    assert_eq!(st.header("cache-control"), Some("no-store"));
    let j = st.json();
    for k in [
        "adasCalibrated",
        "cameraTime",
        "firmware",
        "mock",
        "newParkingVideo",
        "rearCamera",
        "recording",
        "recordingKnown",
        "sdFree",
        "sdMounted",
        "sdTotal",
        "uptime",
        "wifiMode",
    ] {
        assert!(j.get(k).is_some(), "status lacks {k}: {j}");
    }
    assert_eq!(
        (j["firmware"].clone(), j["wifiMode"].clone()),
        (json!("2.2.31ww (mock)"), json!("AP"))
    );
    assert_eq!(j["sdMounted"], json!(true));

    // Bad request bodies get the Go decoder's error text.
    for (body, want) in [
        (
            &b"{bad}"[..],
            "invalid character 'b' looking for beginning of object key string",
        ),
        (
            b"[]",
            "json: cannot unmarshal array into Go value of type struct { Prop string; Value string }",
        ),
        (
            b"{\"value\":1,\"prop\":2}",
            "json: cannot unmarshal number into Go struct field .value of type string",
        ),
    ] {
        let r = request(a, "POST", "/api/settings", &[("X-Camweb", "1")], Some(body));
        assert_eq!((r.status, r.json()["error"].clone()), (400, json!(want)));
    }

    // nvconf: secrets masked, type validated, raw set.
    let n = get(a, "/api/nvconf?type=1").json();
    assert_eq!(n["wireless.ap.wpa.psk"], "••••••");
    assert_eq!(
        get(a, "/api/nvconf?type=0").json()["Camera.Menu.WifiPasswd"],
        "••••••"
    );
    assert_eq!(get(a, "/api/nvconf?type=2").status, 400);
    assert_eq!(
        get(a, "/api/nvconf?type=abc").status,
        200,
        "Atoi failure means type 0"
    );
    let r = api(
        a,
        "POST",
        "/api/nvconf",
        Some(json!({"type": 1, "key": "wireless.ap.ssid", "value": "X"})),
        true,
    );
    assert_eq!(r.status, 200);
    assert_eq!(ts.mock.nv_get(1, "wireless.ap.ssid").expect("nv"), "X");
    let r = api(
        a,
        "POST",
        "/api/nvconf",
        Some(json!({"type": 0, "key": "a;b", "value": "X"})),
        true,
    );
    assert_eq!(r.status, 400);
    let r = api(
        a,
        "POST",
        "/api/nvconf",
        Some(json!({"type": "0", "key": "k", "value": "X"})),
        true,
    );
    assert_eq!(r.status, 400, "string for an int field");

    // time: local wall time, normalisation rules of Go's time.Date.
    let ok = api(
        a,
        "POST",
        "/api/time",
        Some(json!({"year": 2026, "month": 12, "day": 17, "hour": 10, "minute": 75, "second": 0})),
        true,
    );
    assert_eq!(
        ok.json(),
        json!({"cameraTime": "2026-12-17T11:15:00", "ok": true})
    );
    for bad in [
        json!({"year": 2019, "month": 1, "day": 1}),
        json!({"year": 2026, "month": 2, "day": 30}),
        json!({"year": 2026, "month": 13, "day": 1}),
        json!({"year": 2026, "month": 1, "day": 31, "hour": 24}),
    ] {
        let r = api(a, "POST", "/api/time", Some(bad.clone()), true);
        assert_eq!(r.status, 400, "{bad}");
        assert_eq!(
            r.json()["error"],
            "invalid date (camera supports 2020-2037)"
        );
    }
    assert!(
        ts.mock
            .fifo_log()
            .unwrap_or_default()
            .iter()
            .any(|l| l.ends_with("set clock 2026-12-17 11:15:00"))
    );

    // config.txt: comments kept, password length checked, raw mode.
    let c = get(a, "/api/config").json();
    assert_eq!(
        (c["exists"].clone(), c["values"]["wifi_mode"].clone()),
        (json!(true), json!("AP"))
    );
    assert_eq!(c["known"].as_array().map(Vec::len), Some(16));
    let r = api(
        a,
        "PUT",
        "/api/config",
        Some(json!({"values": {"wifi_mode": "STA", "telnet": ""}})),
        true,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let raw = get(a, "/api/config").json()["raw"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        raw.starts_with("wifi_mode=STA # STA/AP/OFF\n") && !raw.contains("telnet="),
        "{raw}"
    );
    let r = api(
        a,
        "PUT",
        "/api/config",
        Some(json!({"values": {"wifi_ap_pass": "short"}})),
        true,
    );
    assert_eq!(
        r.json()["error"],
        "the camera's hotspot password must be exactly 8 characters"
    );
    let r = api(
        a,
        "PUT",
        "/api/config",
        Some(json!({"raw": "a=1\r\nb=2"})),
        true,
    );
    assert_eq!(
        r.json(),
        json!({"ok": true, "values": {"a": "1", "b": "2"}})
    );
    let big = "x".repeat(64 * 1024 + 1);
    assert_eq!(
        api(a, "PUT", "/api/config", Some(json!({"raw": big})), true).json()["error"],
        "config too large"
    );

    // GPS
    let g = get(a, "/api/gps").json();
    assert_eq!(g[0]["name"], "GPSData000001.txt");
    let pts = get(a, "/api/gps/GPSData000001.txt").json();
    assert_eq!(pts.as_array().map(Vec::len), Some(300));
    assert_eq!(
        pts[0],
        json!({"t": 1797502500, "lat": 52.52, "lon": 13.405, "speed": 40, "heading": 45})
    );
    assert_eq!(get(a, "/api/gps/config.txt").status, 400);
    assert_eq!(get(a, "/api/gps/GPSData9.txt").status, 404);

    // debug endpoint exists in mock mode
    assert!(get(a, "/api/debug/fifo").json().is_array());
}

#[test]
fn api_files_and_media() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    let a = ts.addr;
    let r = get(a, "/api/files?category=Normal&camera=front");
    let m = r.json();
    assert_eq!((r.status, m["total"].clone()), (200, json!(3)), "{m}");
    let first = &m["items"][0];
    assert_eq!(first["name"], "NO20261217-101700-000103F.mp4");
    assert!(first["sub"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(
        first["duration"].as_f64().is_some_and(|d| d >= 5.0),
        "{first}"
    );
    let path = first["path"].as_str().expect("path").to_string();
    let r2 = request(
        a,
        "GET",
        &format!("/media/{path}"),
        &[("Range", "bytes=0-99")],
        None,
    );
    assert_eq!(
        (r2.status, r2.header("content-type")),
        (206, Some("video/mp4"))
    );
    assert_eq!(r2.body.len(), 100);
    assert_eq!(get(a, "/media/config.txt").status, 403, "config.txt served");
    let r = api(
        a,
        "POST",
        "/api/files/delete",
        Some(json!({"paths": [path]})),
        true,
    );
    assert_eq!(r.json()["deleted"], 0, "fresh file deleted while recording");
    assert_eq!(r.json()["failed"][&path], "file is still being recorded");
    api(
        a,
        "POST",
        "/api/action",
        Some(json!({"action": "record_stop"})),
        true,
    );
    let r = api(
        a,
        "POST",
        "/api/files/delete",
        Some(json!({"paths": [path]})),
        true,
    );
    assert_eq!(r.json()["deleted"], 1, "{}", r.text());

    // Listing rules: paging, other cameras, bad input, summary.
    let p = get(
        a,
        "/api/files?category=Normal&camera=front&offset=1&limit=1",
    )
    .json();
    assert_eq!(
        (p["total"].clone(), p["items"].as_array().map(Vec::len)),
        (json!(2), Some(1))
    );
    assert_eq!(
        get(a, "/api/files?category=Normal&camera=rear").json()["total"],
        2
    );
    assert_eq!(
        get(a, "/api/files?category=Photo").json()["items"][0]["kind"],
        "photo"
    );
    assert_eq!(
        get(a, "/api/files?category=Nope").json()["error"],
        "unknown category"
    );
    assert_eq!(
        get(a, "/api/files?category=Normal&camera=side").json()["error"],
        "unknown camera"
    );
    let s = get(a, "/api/files/summary").json();
    assert_eq!(s.as_array().map(Vec::len), Some(10));
    assert_eq!(
        (s[0]["category"].clone(), s[0]["camera"].clone()),
        (json!("Event"), json!("front"))
    );
    let many: Vec<String> = (0..501).map(|i| format!("Normal/Front/{i}.mp4")).collect();
    assert_eq!(
        api(
            a,
            "POST",
            "/api/files/delete",
            Some(json!({"paths": many})),
            true
        )
        .json()["error"],
        "too many files"
    );

    // Photo capture writes a new file in the mock.
    api(
        a,
        "POST",
        "/api/action",
        Some(json!({"action": "photo"})),
        true,
    );
    assert_eq!(get(a, "/api/files?category=Photo").json()["total"], 3);
}

#[test]
fn media_ranges_and_conditionals() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    let a = ts.addr;
    let full = get(a, CLIP);
    assert_eq!(full.status, 200);
    let size = full.body.len();
    assert_eq!(
        full.header("content-length"),
        Some(size.to_string().as_str())
    );
    assert_eq!(full.header("accept-ranges"), Some("bytes"));
    assert_eq!(full.header("cache-control"), Some("private, max-age=300"));
    let lm = full
        .header("last-modified")
        .expect("last-modified")
        .to_string();
    let on_disk = std::fs::read(ts.mock.sd_root().join(&CLIP["/media/".len()..])).expect("clip");
    assert_eq!(full.body, on_disk);

    let rg = |h: &[(&str, &str)]| request(a, "GET", CLIP, h, None);
    // Suffix and open-ended ranges.
    let r = rg(&[("Range", "bytes=-10")]);
    assert_eq!((r.status, r.body.as_slice()), (206, &on_disk[size - 10..]));
    assert_eq!(
        r.header("content-range"),
        Some(format!("bytes {}-{}/{size}", size - 10, size - 1).as_str())
    );
    let r = rg(&[("Range", &format!("bytes={}-", size - 5))]);
    assert_eq!(r.body, on_disk[size - 5..]);
    // Spanning a 64 KiB chunk boundary.
    let r = rg(&[("Range", "bytes=65530-131080")]);
    assert_eq!(r.body, on_disk[65530..=131080]);
    // Unsatisfiable and malformed.
    let r = rg(&[("Range", &format!("bytes={size}-"))]);
    assert_eq!(r.status, 416);
    assert_eq!(
        r.header("content-range"),
        Some(format!("bytes */{size}").as_str())
    );
    assert_eq!(r.text(), "invalid range: failed to overlap\n");
    assert_eq!(rg(&[("Range", "bytes=5-1")]).status, 416);
    // More than one range is ignored, like the Go binary (go 1.22 module
    // built by Go 1.26+: httpservecontentmaxranges=1): the whole file.
    for spec in [
        "bytes=0-1,10-12",
        "bytes=0-1,,5-6",
        &format!("bytes=0-,0-{}", size - 1),
    ] {
        let r = rg(&[("Range", spec)]);
        assert_eq!(
            (r.status, r.body.len(), r.header("content-range")),
            (200, size, None),
            "{spec}"
        );
        assert_eq!(r.header("content-type"), Some("video/mp4"));
    }

    // If-Range: a matching date keeps the range, an ETag or old date drops it.
    assert_eq!(rg(&[("Range", "bytes=0-9"), ("If-Range", &lm)]).status, 206);
    assert_eq!(
        rg(&[("Range", "bytes=0-9"), ("If-Range", "\"etag\"")]).status,
        200
    );
    assert_eq!(
        rg(&[
            ("Range", "bytes=0-9"),
            ("If-Range", "Thu, 01 Jan 2015 00:00:00 GMT")
        ])
        .status,
        200
    );
    // If-Modified-Since / If-None-Match / If-Match / If-Unmodified-Since.
    let r = rg(&[("If-Modified-Since", &lm)]);
    assert_eq!(
        (r.status, r.header("content-type"), r.body.len()),
        (304, None, 0)
    );
    assert_eq!(
        rg(&[("If-Modified-Since", "Thu, 01 Jan 2015 00:00:00 GMT")]).status,
        200
    );
    assert_eq!(rg(&[("If-None-Match", "*")]).status, 304);
    assert_eq!(rg(&[("If-None-Match", "\"x\"")]).status, 200);
    assert_eq!(rg(&[("If-Match", "\"x\"")]).status, 412);
    assert_eq!(rg(&[("If-Match", "*")]).status, 200);
    assert_eq!(
        rg(&[("If-Unmodified-Since", "Thu, 01 Jan 2015 00:00:00 GMT")]).status,
        412
    );
    assert_eq!(rg(&[("If-Unmodified-Since", &lm)]).status, 200);

    // HEAD: headers only.
    let h = request(a, "HEAD", CLIP, &[], None);
    assert_eq!(
        (h.status, h.header("content-length")),
        (200, Some(size.to_string().as_str()))
    );
    assert!(h.body.is_empty());
    // download=1 and the other allowed types.
    let d = get(a, &format!("{CLIP}?download=1"));
    assert_eq!(
        d.header("content-disposition"),
        Some("attachment; filename=NO20261217-101500-000101F.mp4")
    );
    let g = get(a, "/media/GPSData000001.txt");
    assert_eq!(g.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(
        get(a, "/media/Photo/Front/PH20261217-101530-000001F.jpg").header("content-type"),
        Some("image/jpeg")
    );
    assert_eq!(
        get(a, "/media/Normal/Front/NO20990101-000000-000001F.mp4").status,
        404
    );
    assert_eq!(get(a, "/media/Normal/Front").status, 403);
}

#[test]
fn api_auth() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("s3cret");
    let r = get(ts.addr, "/api/status");
    assert_eq!(r.status, 401, "no auth");
    assert_eq!(
        r.header("www-authenticate"),
        Some("Basic realm=\"camweb\", charset=\"UTF-8\"")
    );
    assert!(
        r.header("content-security-policy").is_some(),
        "security headers on 401"
    );
    // Basic base64(":s3cret") and base64("any:s3cret")
    let r = request(
        ts.addr,
        "GET",
        "/api/status",
        &[("Authorization", "Basic OnMzY3JldA==")],
        None,
    );
    assert_eq!(r.status, 200, "with auth");
    let r = request(
        ts.addr,
        "GET",
        "/",
        &[("Authorization", "basic YW55OnMzY3JldA==")],
        None,
    );
    assert_eq!(r.status, 200, "any user name, case-insensitive scheme");
    let r = request(
        ts.addr,
        "GET",
        "/",
        &[("Authorization", "Basic YW55Ondyb25n")],
        None,
    );
    assert_eq!(r.status, 401, "wrong password");
}

#[test]
fn static_ui_and_routing() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    let a = ts.addr;
    let r = get(a, "/");
    assert_eq!(
        (r.status, r.header("content-type")),
        (200, Some("text/html; charset=utf-8"))
    );
    assert_eq!(
        r.body,
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/web/index.html")).expect("index")
    );
    assert!(r.header("last-modified").is_none());
    for (p, ct) in [
        ("/app.js", "text/javascript; charset=utf-8"),
        ("/style.css", "text/css; charset=utf-8"),
        ("/icon.svg", "image/svg+xml"),
        ("/live.js", "text/javascript; charset=utf-8"),
    ] {
        let r = get(a, p);
        assert_eq!((r.status, r.header("content-type")), (200, Some(ct)), "{p}");
    }
    assert_eq!(
        request(a, "GET", "/app.js", &[("Range", "bytes=0-9")], None)
            .body
            .len(),
        10
    );
    let r = get(a, "/index.html");
    assert_eq!((r.status, r.header("location")), (301, Some("./")));
    let r = get(a, "/app.js/");
    assert_eq!((r.status, r.header("location")), (301, Some("../app.js")));
    let r = get(a, "/nope");
    assert_eq!((r.status, r.text().as_str()), (404, "404 page not found\n"));
    // Security headers everywhere.
    for k in [
        "content-security-policy",
        "referrer-policy",
        "x-content-type-options",
        "x-frame-options",
        "permissions-policy",
    ] {
        assert!(r.header(k).is_some(), "{k}");
    }
    // ServeMux behaviour: clean-path and trailing-slash redirects, 405 + Allow.
    let r = get(a, "/api/../api/status?x=1");
    assert_eq!(
        (r.status, r.header("location")),
        (307, Some("/api/status?x=1"))
    );
    let r = get(a, "/media");
    assert_eq!((r.status, r.header("location")), (307, Some("/media/")));
    let r = request(a, "POST", "/api/status", &[("X-Camweb", "1")], Some(b"{}"));
    assert_eq!((r.status, r.header("allow")), (405, Some("GET, HEAD")));
    let r = request(a, "DELETE", "/api/settings", &[("X-Camweb", "1")], None);
    assert_eq!(
        (r.status, r.header("allow")),
        (405, Some("GET, HEAD, POST"))
    );
    let r = request(a, "PUT", "/api/firmware", &[], Some(b"x"));
    assert_eq!(
        (r.status, r.text().as_str()),
        (403, "missing X-Camweb header\n")
    );
    // HEAD on an API route runs the GET handler without a body.
    let h = request(a, "HEAD", "/api/status", &[], None);
    assert_eq!((h.status, h.body.len()), (200, 0));
}

#[test]
fn api_firmware_upload() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    let a = ts.addr;
    let mut img = b"#PackTime 20260204112820,spinand\n\n# File Partition: cis.es\n".to_vec();
    img.extend(std::iter::repeat_n(0xffu8, 4 << 20));
    let r = request(
        a,
        "PUT",
        "/api/firmware?force=1",
        &[("X-Camweb", "1")],
        Some(&img),
    );
    assert_eq!(
        r.json(),
        json!({"header": "#PackTime 20260204112820,spinand", "ok": true}),
        "{}",
        r.text()
    );
    let sd = ts.mock.sd_root();
    assert_eq!(
        std::fs::metadata(sd.join("FW_DR2800.bin"))
            .expect("fw")
            .len(),
        img.len() as u64
    );
    assert_eq!(
        std::fs::read(sd.join("FORCEUPD.txt")).expect("forceupd"),
        b"\n"
    );
    let log = ts.mock.fifo_log().unwrap_or_default().join("\n");
    assert!(log.contains("fifo: rec 0"), "recording paused: {log}");
    // A bad image resumes recording.
    let r = request(
        a,
        "PUT",
        "/api/firmware",
        &[("X-Camweb", "1")],
        Some(&vec![b'x'; 5 << 20]),
    );
    assert_eq!(r.status, 400);
    assert_eq!(
        r.json()["error"],
        "not an A800S firmware image (missing #PackTime header)"
    );
    assert!(
        ts.mock
            .fifo_log()
            .unwrap_or_default()
            .last()
            .is_some_and(|l| l.ends_with("fifo: rec 1"))
    );
    // pause=0 leaves recording alone; size limits come from Content-Length.
    let n = ts.mock.fifo_log().map_or(0, |l| l.len());
    let r = request(
        a,
        "PUT",
        "/api/firmware?pause=0",
        &[("X-Camweb", "1")],
        Some(b"#PackTime x"),
    );
    assert_eq!(r.json()["error"], "unexpected firmware size 11 bytes");
    assert_eq!(ts.mock.fifo_log().map_or(0, |l| l.len()), n);
}

/// Reads live messages until `frags` fragments arrived; returns kind counts
/// and the metadata.
fn read_live(
    r: &mut impl Read,
    frags: usize,
) -> (std::collections::BTreeMap<u8, usize>, serde_json::Value) {
    let mut kinds = std::collections::BTreeMap::new();
    let mut meta = serde_json::Value::Null;
    while kinds.get(&LIVE_FRAG).unwrap_or(&0) + kinds.get(&LIVE_KEY_FRAG).unwrap_or(&0) < frags {
        let mut h = [0u8; 5];
        r.read_exact(&mut h)
            .unwrap_or_else(|e| panic!("{e} (kinds {kinds:?})"));
        let mut p = vec![0u8; u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize];
        r.read_exact(&mut p).expect("payload");
        *kinds.entry(h[0]).or_insert(0) += 1;
        if h[0] == LIVE_META {
            meta = serde_json::from_slice(&p).expect("meta json");
        }
        assert_ne!(
            h[0],
            LIVE_ERROR,
            "live error {}",
            String::from_utf8_lossy(&p)
        );
    }
    (kinds, meta)
}

#[test]
fn api_live_stream() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server("");
    for (cam, want) in [("front", "avc1."), ("rear", "hvc1.")] {
        let (status, headers, mut body) =
            open(ts.addr, "GET", &format!("/api/live?cam={cam}"), &[], None);
        assert_eq!(status, 200);
        let h = |k: &str| {
            headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(h("content-type"), Some("application/octet-stream"));
        assert_eq!(h("x-accel-buffering"), Some("no"));
        let (kinds, meta) = read_live(&mut body, 10);
        assert_eq!(
            (kinds.get(&LIVE_META), kinds.get(&LIVE_INIT)),
            (Some(&1), Some(&1)),
            "{cam}: {kinds:?}"
        );
        assert!(
            kinds.get(&LIVE_KEY_FRAG).is_some_and(|n| *n >= 1),
            "{cam}: {kinds:?}"
        );
        assert!(
            meta["codec"].as_str().is_some_and(|c| c.starts_with(want)),
            "{cam}: {meta}"
        );
        assert_eq!(
            (meta["width"].clone(), meta["height"].clone()),
            (json!(1280), json!(720)),
            "{cam}: {meta}"
        );
        assert_eq!(meta["format"], if cam == "front" { "h264" } else { "h265" });
    }
}

#[test]
fn live_viewer_limit_and_release() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server_with("", 1);
    let (s1, _, mut b1) = open(ts.addr, "GET", "/api/live?cam=front", &[], None);
    assert_eq!(s1, 200);
    read_live(&mut b1, 2);
    let r = get(ts.addr, "/api/live?cam=rear");
    assert_eq!(
        (r.status, r.text().as_str()),
        (503, "too many live viewers\n")
    );
    drop(b1); // client goes away: the slot is released once a write fails
    let mut ok = false;
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if ts.state.live.viewers() == 0 {
            ok = true;
            break;
        }
    }
    assert!(ok, "viewer slot not released");
    let (s2, _, mut b2) = open(ts.addr, "GET", "/api/live?cam=rear", &[], None);
    assert_eq!(s2, 200);
    read_live(&mut b2, 1);
}
