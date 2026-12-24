//! The `dtt-release` command line as the release workflow runs it
//! (tools/release/package-camera.sh, .github/workflows/release.yml), with a throwaway
//! key in a temp dir: keygen → pubkey → prepare → sign (key on stdin) → pack →
//! verify → release-index, and the exact shape of release.json.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_dtt-release")
}

/// A directory of one test, removed when the test is done with it. Kept after a failed test.
struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn tmp(tag: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!("dtt-release-cli-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

fn run(args: &[&str], stdin: Option<&[u8]>) -> (bool, String, String) {
    let mut c = Command::new(bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(i) = stdin {
        c.stdin.take().unwrap().write_all(i).unwrap();
    }
    drop(c.stdin.take());
    let o = c.wait_with_output().unwrap();
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn ok(args: &[&str], stdin: Option<&[u8]>) -> String {
    let (s, out, err) = run(args, stdin);
    assert!(s, "dtt-release {args:?} failed: {err}{out}");
    out
}

fn field<'a>(out: &'a str, name: &str) -> &'a str {
    out.lines()
        .find_map(|l| l.strip_prefix(name))
        .map(str::trim)
        .unwrap_or_else(|| panic!("no {name} in {out}"))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// Makes a signed package the way package-camera.sh does; returns (package, public key).
fn signed_package(dir: &Path, version: &str, counter: &str) -> (PathBuf, String) {
    let key = dir.join("throwaway.key");
    let out = ok(&["keygen", "--out", s(&key)], None);
    let pk = field(&out, "public_key").to_string();
    // The workflow passes the GitHub secret on stdin; it is the keygen file as written.
    let seed = std::fs::read(&key).unwrap();
    assert_eq!(seed.len(), 65, "64 hex + newline, like DTT_RELEASE_KEY");
    let out = ok(&["pubkey", "--key-file", "-"], Some(&seed));
    assert_eq!(field(&out, "public_key"), pk);

    let slot = dir.join("slot.img");
    let mut img: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    img.resize(img.len().div_ceil(2048) * 2048, 0);
    std::fs::write(&slot, &img).unwrap();
    let rel = dir.join("rel");
    ok(
        &[
            "prepare",
            "--out",
            s(&rel),
            "--version",
            version,
            "--counter",
            counter,
            "--min-counter",
            counter,
            "--public-key",
            &pk,
            "--slot",
            s(&slot),
        ],
        None,
    );
    ok(
        &[
            "sign",
            "--dir",
            s(&rel),
            "--public-key",
            &pk,
            "--key-file",
            "-",
        ],
        Some(&seed),
    );
    let pkg = dir.join(format!("dtt-dashcam-{version}.dttpkg"));
    ok(&["pack", "--dir", s(&rel), "--out", s(&pkg)], None);
    let v = ok(&["verify", "--package", s(&pkg), "--public-key", &pk], None);
    assert!(
        v.starts_with(&format!(
            "ok: dtt-os-a800s {version} counter {counter} (min {counter})"
        )),
        "{v}"
    );
    (pkg, pk)
}

fn apk(dir: &Path, name: &str, fill: u8) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, vec![fill; 1000 + fill as usize]).unwrap();
    p
}

const CERT: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn index_args<'a>(pkg: &'a Path, pk: &'a str, full: &'a str, live: &'a str) -> Vec<&'a str> {
    vec![
        "release-index",
        "--tag",
        "v1.2.0",
        "--published-at",
        "2026-12-20T12:00:00Z",
        "--public-key",
        pk,
        "--camera",
        s(pkg),
        "--app",
        full,
        "--app",
        live,
    ]
}

#[test]
fn workflow_round_trip_and_release_json_shape() {
    let dir = tmp("round-trip");
    let (pkg, pk) = signed_package(&dir, "1.2.0", "10200");
    let full = apk(&dir, "dtt-a800s-full-1.2.0.apk", 1);
    let live = apk(&dir, "dtt-a800s-live-1.2.0.apk", 2);
    let fa = format!(
        "flavor=full,package=dtt.a800s,version_code=10200,version_name=1.2.0,cert_sha256={CERT},file={}",
        s(&full)
    );
    let la = format!(
        "flavor=live,package=dtt.a800s.live,version_code=10200,version_name=1.2.0,cert_sha256={CERT},file={}",
        s(&live)
    );
    let out_file = dir.join("release.json");
    let mut args = index_args(&pkg, &pk, &fa, &la);
    args.extend(["--out", s(&out_file)]);
    ok(&args, None);
    let text = std::fs::read_to_string(&out_file).unwrap();
    assert!(text.ends_with("}\n") && text.lines().count() == 1);

    // Exact keys, in the documented order.
    let keys =
        |v: &serde_json::Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    // Order as written (serde_json here may sort keys: check the text too).
    let pos = |k: &str| text.find(&format!("\"{k}\":")).unwrap();
    assert!(
        pos("format") < pos("tag")
            && pos("tag") < pos("version")
            && pos("published_at") < pos("app")
            && pos("app") < pos("camera")
    );
    let mut top = keys(&v);
    top.sort();
    assert_eq!(
        top,
        [
            "addons",
            "app",
            "camera",
            "format",
            "published_at",
            "tag",
            "version"
        ]
    );
    // None given here; tools/release/test.sh has a release with the navigation add-on.
    assert_eq!(v["addons"], serde_json::json!([]));
    assert_eq!(v["format"], 1);
    assert_eq!(v["tag"], "v1.2.0");
    assert_eq!(v["version"], "1.2.0");
    assert_eq!(v["published_at"], "2026-12-20T12:00:00Z");

    let app = v["app"].as_array().unwrap();
    assert_eq!(app.len(), 2);
    for (a, (flavor, package, file)) in app.iter().zip([
        ("full", "dtt.a800s", &full),
        ("live", "dtt.a800s.live", &live),
    ]) {
        let mut k = keys(a);
        k.sort();
        assert_eq!(
            k,
            [
                "asset",
                "cert_sha256",
                "flavor",
                "package",
                "sha256",
                "size",
                "version_code",
                "version_name"
            ]
        );
        let bytes = std::fs::read(file).unwrap();
        assert_eq!(a["flavor"], flavor);
        assert_eq!(a["package"], package);
        assert_eq!(a["version_code"], 10200);
        assert_eq!(a["version_name"], "1.2.0");
        assert_eq!(a["asset"], file.file_name().unwrap().to_str().unwrap());
        assert_eq!(a["sha256"], dtt_release::sha256_hex(&bytes));
        assert_eq!(a["size"], bytes.len() as u64);
        assert_eq!(a["cert_sha256"], CERT);
    }

    let c = &v["camera"];
    let mut k = keys(c);
    k.sort();
    assert_eq!(
        k,
        [
            "asset",
            "counter",
            "min_counter",
            "release_key_id",
            "scope",
            "sha256",
            "size",
            "version"
        ]
    );
    let bytes = std::fs::read(&pkg).unwrap();
    assert_eq!(c["version"], "1.2.0");
    assert_eq!(c["counter"], 10200);
    assert_eq!(c["min_counter"], 10200);
    assert_eq!(c["asset"], "dtt-dashcam-1.2.0.dttpkg");
    assert_eq!(c["sha256"], dtt_release::sha256_hex(&bytes));
    assert_eq!(c["size"], bytes.len() as u64);
    let pkb = dtt_updater::unhex::<32>(&pk).unwrap();
    assert_eq!(c["release_key_id"], dtt_updater::keys::key_id(&pkb));
    assert_eq!(c["scope"], "reboot");
}

#[test]
fn release_index_refuses_mismatches() {
    let dir = tmp("refuse");
    let (pkg, pk) = signed_package(&dir, "1.2.0", "10200");
    let full = apk(&dir, "dtt-a800s-full-1.2.0.apk", 1);
    let live = apk(&dir, "dtt-a800s-live-1.2.0.apk", 2);
    let app = |flavor: &str, package: &str, code: &str, name: &str, cert: &str, f: &Path| {
        format!(
            "flavor={flavor},package={package},version_code={code},version_name={name},cert_sha256={cert},file={}",
            s(f)
        )
    };
    let good_full = app("full", "dtt.a800s", "10200", "1.2.0", CERT, &full);
    let good_live = app("live", "dtt.a800s.live", "10200", "1.2.0", CERT, &live);
    assert!(run(&index_args(&pkg, &pk, &good_full, &good_live), None).0);

    let cases = [
        app("full", "dtt.a800s.debug", "10200", "1.2.0", CERT, &full),
        app("full", "dtt.a800s", "10200", "1.2.1", CERT, &full),
        app("full", "dtt.a800s", "10201", "1.2.0", CERT, &full),
        app(
            "full",
            "dtt.a800s",
            "10200",
            "1.2.0",
            &CERT.replace('f', "e"),
            &full,
        ),
        app("full", "dtt.a800s", "10200", "1.2.0", "ABC", &full),
        app("live", "dtt.a800s.live", "10200", "1.2.0", CERT, &live),
    ];
    for bad in &cases {
        let (okk, _, err) = run(&index_args(&pkg, &pk, bad, &good_live), None);
        assert!(!okk, "accepted {bad}");
        assert!(err.starts_with("dtt-release: "), "{err}");
    }
    // Wrong tag for the package, wrong key, bad time.
    let mut a = index_args(&pkg, &pk, &good_full, &good_live);
    a[2] = "v1.2.1";
    assert!(!run(&a, None).0);
    let other = "11".repeat(32);
    let mut a = index_args(&pkg, &pk, &good_full, &good_live);
    a[6] = &other;
    assert!(!run(&a, None).0);
    let mut a = index_args(&pkg, &pk, &good_full, &good_live);
    a[4] = "2026-12-20 12:00:00";
    assert!(!run(&a, None).0);
}
