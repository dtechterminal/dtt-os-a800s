//! `diagbundle`: reads a DTT OS diagnostics bundle (docs/DIAGNOSTICS.md "Reading a bundle").
//!
//! ```text
//! diagbundle summary REPORT.zip        what happened, at a glance
//! diagbundle unpack REPORT.zip [DIR]   every file to DIR (default: the zip's name without .zip)
//! diagbundle check REPORT.zip          exit 1 if the redaction rules would still change a line
//! ```
//!
//! A bundle is either the camera's (`GET /api/v1/diagnostics`: `manifest.json`, `logs/…`) or
//! the app's report (`report.json`, `issue.md`, `app/…`, the camera's files under `camera/`).
//!
//! Anyone can attach a zip to an issue, so nothing in one reaches the terminal as it is:
//! control characters are printed as escapes ([`one_line`]).

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use dtt_core::bundle::{self, Entry};
use dtt_core::redact::Redactor;
use serde_json::Value;

/// Bundles are small; these only stop a hostile file.
const MAX_ENTRY: usize = 64 << 20;
const MAX_TOTAL: usize = 256 << 20;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let run = || -> Result<ExitCode, String> {
        match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["summary", f] => {
                print!("{}", summary(&load(f)?));
                Ok(ExitCode::SUCCESS)
            }
            ["unpack", f] => unpack(f, &default_dir(f)).map(|_| ExitCode::SUCCESS),
            ["unpack", f, d] => unpack(f, Path::new(d)).map(|_| ExitCode::SUCCESS),
            ["check", f] => {
                let leaks = check(&load(f)?);
                for l in &leaks {
                    println!("{l}");
                }
                if leaks.is_empty() {
                    println!("clean: the redaction rules change nothing");
                    Ok(ExitCode::SUCCESS)
                } else {
                    println!("{} line(s) the rules would still change", leaks.len());
                    Ok(ExitCode::FAILURE)
                }
            }
            _ => {
                eprintln!(
                    "usage: diagbundle summary|check REPORT.zip\n       diagbundle unpack REPORT.zip [DIR]"
                );
                Ok(ExitCode::from(2))
            }
        }
    };
    match run() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("diagbundle: {}", one_line(&e));
            ExitCode::FAILURE
        }
    }
}

/// Text from a bundle for one line of output: control characters (ESC, the C1 range, carriage
/// return, a newline in a name or a value) as Rust escapes; tabs and all other text as it is.
fn one_line(t: &str) -> String {
    let mut o = String::with_capacity(t.len());
    for c in t.chars() {
        if c.is_control() && c != '\t' {
            o.extend(c.escape_default());
        } else {
            o.push(c);
        }
    }
    o
}

fn load(f: &str) -> Result<Vec<Entry>, String> {
    let b = std::fs::read(f).map_err(|e| format!("{f}: {e}"))?;
    bundle::read(&b, MAX_ENTRY, MAX_TOTAL).map_err(|e| format!("{f}: {e}"))
}

fn default_dir(f: &str) -> PathBuf {
    let p = Path::new(f);
    p.with_extension("")
}

/// A name inside the archive as a relative path with no `..` or root: else `None`.
pub fn safe_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    let ok = p.components().all(|c| matches!(c, Component::Normal(_)));
    (ok && !name.is_empty()).then(|| p.to_path_buf())
}

fn unpack(f: &str, dir: &Path) -> Result<(), String> {
    let entries = load(f)?;
    for e in &entries {
        let rel = safe_path(&e.name).ok_or(format!("unsafe name in the archive: {:?}", e.name))?;
        let out = dir.join(rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|x| format!("{}: {x}", parent.display()))?;
        }
        std::fs::write(&out, &e.data).map_err(|x| format!("{}: {x}", out.display()))?;
        println!("{}", one_line(&out.display().to_string()));
    }
    Ok(())
}

fn text(e: &Entry) -> String {
    String::from_utf8_lossy(&e.data).into_owned()
}

fn json_of(entries: &[Entry], name: &str) -> Option<Value> {
    entries
        .iter()
        .find(|e| e.name == name)
        .and_then(|e| serde_json::from_slice(&e.data).ok())
}

fn s(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Words that make a log line worth showing.
fn interesting(l: &str) -> bool {
    let low = l.to_ascii_lowercase();
    [
        "error",
        "fail",
        "panic",
        "oops",
        "segfault",
        "exited",
        "killed",
        "timeout",
        "timed out",
        "warn",
        "crash",
        "fatal",
        "unable",
        "denied",
        "refused",
        "oom",
        "watchdog",
        " e ",
        " w ",
    ]
    .iter()
    .any(|w| low.contains(w))
}

/// The human summary (see the module docs).
pub fn summary(entries: &[Entry]) -> String {
    let mut o = String::new();
    let mut line = |t: String| {
        o.push_str(&one_line(&t));
        o.push('\n');
    };
    if let Some(r) = json_of(entries, "report.json") {
        line(format!(
            "App report ({}), {}",
            s(&r["format"]),
            s(&r["created"])
        ));
        line(format!("  kind:        {}", s(&r["kind"])));
        // Both are whatever label and value pairs the app wrote.
        for part in ["app", "camera"] {
            for (k, v) in r[part].as_object().into_iter().flatten() {
                line(format!("  {part}: {k}: {}", s(v)));
            }
        }
        for n in r["notes"].as_array().into_iter().flatten() {
            line(format!("  note:        {}", s(n)));
        }
        line(String::new());
    }
    // The title and the user's words, as far as the versions and the log excerpt.
    if let Some(e) = entries.iter().find(|e| e.name == "issue.md") {
        let t = text(e);
        for l in t
            .lines()
            .take_while(|l| !matches!(*l, "### Versions" | "### Log excerpt"))
            .filter(|l| !l.is_empty() && !l.starts_with("<!--"))
        {
            line(format!("  {l}"));
        }
        line(String::new());
    }
    for prefix in ["", "camera/"] {
        let Some(m) = json_of(entries, &format!("{prefix}manifest.json")) else {
            continue;
        };
        line(format!(
            "Camera bundle ({}), {} (clock {}), uptime {} s",
            s(&m["format"]),
            s(&m["created"]),
            if m["time_valid"] == true {
                "set"
            } else {
                "NOT set"
            },
            s(&m["uptime_s"])
        ));
        if let Some(v) = json_of(entries, &format!("{prefix}versions.json")) {
            line(format!("  release:     {}", s(&v["release"]["version"])));
            line(format!(
                "  camweb:      {} (git {})",
                s(&v["camweb"]),
                s(&v["git_rev"])
            ));
            line(format!(
                "  recorder:    {} (firmware {}, recorderd md5 {})",
                s(&v["recorder"]),
                s(&v["recorder_firmware"]),
                s(&v["recorderd_md5"])
            ));
            line(format!(
                "  PackTime:    {}",
                s(&v["boot"]["uboot"]["PackTime"])
            ));
        }
        if let Some(y) = json_of(entries, &format!("{prefix}system.json")) {
            line(format!(
                "  temps:       SoC {} °C, battery {} °C",
                s(&y["temperatures"]["soc_c"]),
                s(&y["temperatures"]["battery_c"])
            ));
            line(format!(
                "  memory:      available {} of {}",
                s(&y["memory"]["MemAvailable"]),
                s(&y["memory"]["MemTotal"])
            ));
            let c = &y["card"];
            line(format!(
                "  card:        {} {}, free {} of {} bytes",
                s(&c["mount"]["fs"]),
                s(&c["device"]["name"]),
                s(&c["free_bytes"]),
                s(&c["total_bytes"])
            ));
            if let Some(svcs) = y["supervisor"]["services"].as_array() {
                let bad: Vec<String> = svcs
                    .iter()
                    .filter(|v| {
                        v["restarts"].as_u64().unwrap_or(0) > 0
                            || v["failures"].as_u64().unwrap_or(0) > 0
                            || !matches!(v["state"].as_str(), Some("running" | "done" | "stopped"))
                    })
                    .map(|v| {
                        format!(
                            "{} {} (restarts {}, failures {})",
                            s(&v["name"]),
                            s(&v["state"]),
                            s(&v["restarts"]),
                            s(&v["failures"])
                        )
                    })
                    .collect();
                line(format!(
                    "  services:    {} listed; attention: {}",
                    svcs.len(),
                    if bad.is_empty() {
                        "none".into()
                    } else {
                        bad.join(", ")
                    }
                ));
            }
        }
        if let Some(st) = json_of(entries, &format!("{prefix}status.json")) {
            for k in ["recording", "storage", "thermal", "gps"] {
                if !st[k].is_null() {
                    line(format!("  status.{k:<9} {}", st[k]));
                }
            }
        }
        for n in &m["notes"].as_array().cloned().unwrap_or_default() {
            line(format!("  note:        {}", s(n)));
        }
        line(String::new());
    }
    // Logs: line counts by source, and what looks wrong.
    for e in entries
        .iter()
        .filter(|e| e.name.ends_with(".log") || e.name.ends_with("logcat.txt"))
    {
        let t = text(e);
        let mut by: BTreeMap<String, usize> = BTreeMap::new();
        for l in t.lines() {
            // `   12.345 netd: …` (camera) or `… I link: …` (app).
            let f: Vec<&str> = l.split_whitespace().collect();
            let src = f
                .iter()
                .find(|w| w.ends_with(':') && w.len() > 1)
                .map_or("?", |w| w.trim_end_matches(':'));
            *by.entry(src.to_owned()).or_default() += 1;
        }
        let total = t.lines().count();
        let top: Vec<String> = {
            let mut v: Vec<_> = by.into_iter().collect();
            v.sort_by_key(|x| std::cmp::Reverse(x.1));
            v.into_iter()
                .take(8)
                .map(|(k, n)| format!("{k} {n}"))
                .collect()
        };
        line(format!("{} — {total} lines; {}", e.name, top.join(", ")));
        let bad: Vec<&str> = t.lines().filter(|l| interesting(l)).collect();
        for l in bad.iter().rev().take(15).rev() {
            line(format!("  ! {l}"));
        }
        if bad.len() > 15 {
            line(format!("  … {} more such lines", bad.len() - 15));
        }
        if e.name.ends_with("current.log") || e.name.ends_with("app.log") {
            line("  last lines:".into());
            let all: Vec<&str> = t.lines().collect();
            for l in &all[all.len().saturating_sub(10)..] {
                line(format!("    {l}"));
            }
        }
    }
    o
}

/// A JSON-lines line as the redaction writes it back (keys sorted, compact), else as it is.
fn normalized(l: &str) -> String {
    if let Some(i) = l.find('{')
        && let Ok(v) = serde_json::from_str::<Value>(&l[i..])
    {
        return format!("{}{}", &l[..i], v);
    }
    l.to_owned()
}

/// Lines the shared rules would still change: something private may be left.
pub fn check(entries: &[Entry]) -> Vec<String> {
    let red = Redactor::new();
    let mut out = Vec::new();
    for e in entries {
        if e.name.ends_with(".zip") {
            out.push(one_line(&format!(
                "{}: a nested archive (unpack and check it too)",
                e.name
            )));
            continue;
        }
        let t = text(e);
        for (i, l) in t.lines().enumerate() {
            if red.json_line(l) != normalized(l) {
                out.push(one_line(&format!("{}:{}: {}", e.name, i + 1, l)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::bundle::ZipWriter;

    fn sample(private: bool) -> Vec<Entry> {
        let mut z = ZipWriter::new(1_797_758_130);
        z.add("manifest.json", br#"{"format":"dtt-diag-camera-v1","created":"2026-12-20T09:15:30Z","time_valid":true,"uptime_s":4521,"notes":["older boots left out"]}"#);
        z.add("versions.json", br#"{"release":{"version":"1.2.0"},"camweb":"0.1.0","git_rev":"583e2f6abcde","recorder":"recorderd","recorder_firmware":"","recorderd_md5":"0cc175b9c0f1b6a831c399e269772661","boot":{"uboot":{"PackTime":"20261220091530"}}}"#);
        z.add("system.json", br#"{"temperatures":{"soc_c":71.5,"battery_c":44},"memory":{"MemTotal":"121856 kB","MemAvailable":"74120 kB"},"card":{"mount":{"fs":"vfat"},"device":{"name":"SD64G"},"free_bytes":1024,"total_bytes":4096},"supervisor":{"services":[{"name":"netd","state":"running","restarts":2,"failures":0},{"name":"camweb","state":"running","restarts":0,"failures":0}]}}"#);
        let log = if private {
            "    13.002 netd: STA 3c:28:6d:aa:bb:cc associated\n"
        } else {
            "    12.345 supervisor: dtt-supervisor: netd exited: Code(1)\n    13.002 netd: STA 3c:28:6d:xx:xx:xx associated\n"
        };
        z.add("logs/current.log", log.as_bytes());
        bundle::read(&z.finish(), 1 << 20, 1 << 22).unwrap()
    }

    #[test]
    fn summarises() {
        let out = summary(&sample(false));
        assert!(out.contains("uptime 4521 s"), "{out}");
        assert!(out.contains("release:     1.2.0"), "{out}");
        assert!(out.contains("PackTime:    20261220091530"), "{out}");
        assert!(
            out.contains("netd running (restarts 2, failures 0)"),
            "{out}"
        );
        assert!(out.contains("! "), "{out}");
        assert!(out.contains("netd exited: Code(1)"), "{out}");
        assert!(out.contains("note:        older boots left out"), "{out}");
    }

    /// A report of the app (`DiagReport.reportJson`, `IssueReport.markdown`) after the rules
    /// it goes through before it is saved.
    #[test]
    fn summarises_an_app_report() {
        let red = Redactor::new();
        let report = r#"{"format":"dtt-diag-report-v1","kind":"camera","created":"2026-12-22T08:10:00Z","app":{"App":"1.4.0 (140) dtt.a800s release core","Phone":"Google Pixel 9","Model":"Google Pixel 9","Android":"16 (API 36)"},"camera":{"Camera release":"1.4.0 (12)","Recorder":"recorderd"},"files":["report.json","issue.md"],"notes":["camera: logs/boot-00001-00.log is larger than 4096 KiB, left out"]}"#;
        let issue = "<!-- camera.yml -->\n# [camera] Card error after a reboot\n\n### What happened?\n\nThe card was full.\nThen it stopped.\n\n### Steps to reproduce\n\nStart the car.\n\n### Versions\n\n```text\nApp: 1.4.0\n```\n\n### Log excerpt\n\n```text\n[app] a line\n```\n";
        let mut z = ZipWriter::new(1_797_758_130);
        z.add("report.json", red.json_text(report).as_bytes());
        z.add("issue.md", red.text(issue).as_bytes());
        let out = summary(&bundle::read(&z.finish(), 1 << 20, 1 << 22).unwrap());
        for want in [
            "kind:        camera",
            "app: App: 1.4.0 (140) dtt.a800s release core",
            "app: Model: Google Pixel 9",
            "app: Android: 16 (API 36)",
            "camera: Camera release: 1.4.0 (12)",
            "camera: Recorder: recorderd",
            "note:        camera: logs/boot-00001-00.log is larger",
            "# [camera] Card error after a reboot",
            "The card was full.",
            "Then it stopped.",
            "Start the car.",
        ] {
            assert!(out.contains(want), "{want} missing in {out}");
        }
        assert!(!out.contains("[app] a line"), "{out}");
        assert!(!out.contains(": -"), "{out}");
    }

    /// Whatever a bundle holds, no control character but newline and tab is printed, and a
    /// value can not make a line of its own. Other text is left alone.
    #[test]
    fn a_hostile_bundle_prints_no_escapes() {
        let evil = "\u{1b}]0;owned\u{7}\u{1b}[2K\u{1b}[1A\u{9b}31m\rfail 3c:28:6d:aa:bb:cc é 71 °C";
        let json = serde_json::json!({
            "format": evil, "kind": format!("app\n{evil}"), "created": evil,
            "app": {evil: evil}, "camera": {"x": evil}, "notes": [evil, "a\nclean: faked"],
            "time_valid": true, "uptime_s": evil,
        })
        .to_string();
        let mut z = ZipWriter::new(1_797_758_130);
        z.add("report.json", json.as_bytes());
        z.add("manifest.json", json.as_bytes());
        z.add("issue.md", format!("# {evil}\n{evil}\n").as_bytes());
        z.add("app/app.log", format!("{evil}\n{evil}: x\n").as_bytes());
        z.add("a\u{1b}[2K\nb.log", evil.as_bytes());
        z.add("in\u{1b}[2K.zip", b"PK");
        let entries = bundle::read(&z.finish(), 1 << 20, 1 << 22).unwrap();
        let out = summary(&entries);
        let leaks = check(&entries);
        assert!(leaks.len() >= 3, "{leaks:?}");
        for t in leaks.iter().map(String::as_str).chain(out.lines()) {
            assert!(!t.contains(|c: char| c.is_control() && c != '\t'), "{t:?}");
        }
        assert!(!out.lines().any(|l| l.starts_with("clean")), "{out}");
        assert!(out.contains("\\u{1b}]0;owned\\u{7}"), "{out}");
        assert!(out.contains("é 71 °C"), "{out}");
    }

    #[test]
    fn checks_for_leftovers() {
        assert!(
            check(&sample(false)).is_empty(),
            "{:?}",
            check(&sample(false))
        );
        let leaks = check(&sample(true));
        assert_eq!(leaks.len(), 1, "{leaks:?}");
        assert!(leaks[0].starts_with("logs/current.log:1:"));
    }

    #[test]
    fn unsafe_names() {
        assert!(safe_path("logs/current.log").is_some());
        assert!(safe_path("../etc/passwd").is_none());
        assert!(safe_path("/etc/passwd").is_none());
        assert!(safe_path("a/../../b").is_none());
        assert!(safe_path("").is_none());
    }
}
