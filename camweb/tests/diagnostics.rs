//! `GET /api/v1/diagnostics` (API.md §19) end to end, in mock mode: authenticated only, a ZIP
//! the shared reader opens, the files the bundle promises, and nothing private in it. The logs
//! are synthetic (written here, as the supervisor's log store would).

mod common;

use common::{api, test_server};
use dtt_core::bundle;
use dtt_core::client::ClientError;

fn entry<'a>(e: &'a [bundle::Entry], name: &str) -> &'a str {
    let x = e.iter().find(|x| x.name == name).unwrap_or_else(|| {
        panic!(
            "no {name} in {:?}",
            e.iter().map(|x| &x.name).collect::<Vec<_>>()
        )
    });
    std::str::from_utf8(&x.data).unwrap()
}

#[test]
fn bundle_is_signed_complete_and_redacted() {
    let srv = test_server();
    let data = srv.dir.path().join("data");
    let logs = data.join("logs");
    std::fs::create_dir_all(logs.join("ram")).unwrap();
    std::fs::create_dir_all(logs.join("card")).unwrap();
    let hotspot_pass = {
        let v1 = &srv.state.v1;
        let g = v1.lock();
        camweb::v1::control::hotspot(v1, &g).passphrase
    };
    std::fs::write(
        logs.join("ram/current.log"),
        format!(
            "    12.345 supervisor: dtt-supervisor: netd started (pid 412)\n\
             \x20   13.002 netd: hostapd: wlan0: STA 3c:28:6d:aa:bb:cc IEEE 802.11: associated\n\
             \x20   13.500 netd: hotspot up, passphrase {hotspot_pass}\n\
             \x20   14.881 cardv: [GPS] $GNRMC,091512.00,A,4807.0380,N,01131.0000,E,0.0,,201226,,,A*7B\n\
             \x20   16.000 camweb: client signed in as jane@example.org\n"
        ),
    )
    .unwrap();
    std::fs::write(
        logs.join("ram/state.json"),
        r#"{"active":0,"stores":[{"seq":7,"part":0,"part_bytes":10}]}"#,
    )
    .unwrap();
    std::fs::write(
        logs.join("card/boot-00006-00.log"),
        "# dtt-log boot 6\n   100.000 recorderd: crash lat=48.1173 lon=11.5167\n",
    )
    .unwrap();
    std::fs::write(
        logs.join("card/boot-00007-00.log"),
        "# the current boot: not a previous one\n",
    )
    .unwrap();
    std::fs::write(
        data.join("activity.jsonl"),
        "0000000000000000000000000000000000000000000000000000000000000000 {\"seq\":1,\"kind\":\"mark\",\"data\":{\"lat\":52.520008,\"lon\":13.404954}}\n",
    )
    .unwrap();

    // Not without a signature or a session.
    let r = api(srv.addr, "GET", "/api/v1/diagnostics", None, true);
    assert_eq!(r.status, 401, "{}", r.text());

    let phone = srv.pair("Pixel of Jane Doe");
    // A phone with a name too short for the redactor's words, and a browser that is gone.
    srv.pair("Maria");
    srv.browser_login("Laptop of Oskar");
    let gone = srv.state.v1.lock().clients.last().unwrap().kid.clone();
    assert!(camweb::v1::control::revoke_kid(&srv.state.v1, &gone).is_some());
    let hello = phone.client.hello().unwrap();
    assert!(hello.features.iter().any(|f| f == "diagnostics"));
    let zip = phone.client.diagnostics(None).unwrap();
    let e = bundle::read(&zip, 8 << 20, 32 << 20).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(entry(&e, "manifest.json")).unwrap();
    assert_eq!(manifest["format"], bundle::CAMERA_FORMAT);
    for f in [
        "versions.json",
        "status.json",
        "system.json",
        "settings.json",
        "events.json",
        "activity.jsonl",
        "logs/current.log",
        "logs/card/boot-00006.log",
    ] {
        entry(&e, f);
        assert!(
            manifest["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x["name"] == f),
            "{f} in the manifest"
        );
    }
    assert!(
        !e.iter().any(|x| x.name == "logs/card/boot-00007.log"),
        "the current boot is current.log"
    );
    let current = entry(&e, "logs/current.log");
    assert!(current.contains("netd started (pid 412)"), "{current}");
    assert!(current.contains("STA 3c:28:6d:xx:xx:xx"), "{current}");
    assert!(
        current.contains("$GNRMC,091512.00,A,,,,,0.0,,201226,,,A*--"),
        "{current}"
    );
    assert!(current.contains("[email]"), "{current}");
    assert!(current.contains("passphrase [secret]"), "{current}");
    assert!(entry(&e, "logs/card/boot-00006.log").contains("lat=[gps] lon=[gps]"));
    assert!(entry(&e, "activity.jsonl").contains(r#""lat":"[gps]""#));
    // Nothing private anywhere: the hotspot passphrase, the phone's name, positions.
    for x in &e {
        let t = String::from_utf8_lossy(&x.data);
        for bad in [
            hotspot_pass.as_str(),
            "Jane Doe",
            "Maria",
            "Oskar",
            "jane@example.org",
            "4807.0380",
            "52.520008",
            "aa:bb:cc",
        ] {
            assert!(!t.contains(bad), "{bad} in {}", x.name);
        }
    }
    // The events themselves are there, with the kid.
    let events: serde_json::Value = serde_json::from_str(entry(&e, "events.json")).unwrap();
    let revoked = events["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["change"] == "revoked")
        .expect("the revocation");
    assert_eq!(
        (&revoked["name"], &revoked["kid"]),
        (&"[id]".into(), &gone.into())
    );
    let versions: serde_json::Value = serde_json::from_str(entry(&e, "versions.json")).unwrap();
    assert_eq!(versions["camweb"], env!("CARGO_PKG_VERSION"));
    let settings: serde_json::Value = serde_json::from_str(entry(&e, "settings.json")).unwrap();
    assert!(settings["values"].is_object());

    // boots=0: no previous boot; out of range: 400.
    let e0 = bundle::read(
        &phone.client.diagnostics(Some(0)).unwrap(),
        8 << 20,
        32 << 20,
    )
    .unwrap();
    assert!(!e0.iter().any(|x| x.name.starts_with("logs/card/")));
    match phone.client.diagnostics(Some(99)) {
        Err(ClientError::Api { status: 400, .. }) => {}
        other => panic!("{other:?}"),
    }
}
