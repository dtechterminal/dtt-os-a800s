//! `GET /api/v1/diagnostics` (API.md §19, docs/DIAGNOSTICS.md): one ZIP archive with what a
//! maintainer needs to understand a problem, redacted on the camera before it leaves.
//!
//! - `manifest.json`: the format, the camera time and uptime, every file with its size.
//! - `versions.json`: release, camweb and its git revision, the recorder's firmware, the U-Boot
//!   `PackTime` (from the supervisor), recorderd's MD5, the kernel.
//! - `status.json`: the status document (§5.2): recording, storage, thermal, GPS fix state.
//! - `system.json`: uptime, load, memory, temperatures, the SD card (mount, size, free, the
//!   card's name, maker and date; never its serial or CID), the supervisor's service table
//!   (states, restarts, failures: the recent faults).
//! - `recorderd.json` (recorderd boots: its status with the pipeline's instruments, asked for
//!   with `detail`), `netd.json` (without passphrases), `settings.json`
//!   (only enumerated, boolean and numeric values), `events.json` (the last 100 history items),
//!   `activity.jsonl` (the last 200 entries of `/data/activity.jsonl`).
//! - `logs/current.log`, and `logs/<store>/boot-NNNNN.log` for the newest previous boots
//!   (`?boots=`, default 3, at most 8) from the supervisor's log store.
//!
//! Every text goes through `dtt_core::redact` with what camweb knows to be secret: the hotspot's
//! passphrase and name, the home network's name, the paired clients' names, the camera id. The
//! log store was redacted when it was written; this is the second pass.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dtt_core::bundle::{CAMERA_FORMAT, ZipWriter};
use dtt_core::redact::Redactor;
use hyper::StatusCode;
use hyper::header::HeaderMap;
use serde_json::{Map, Value, json};

use super::http::{ApiError, HResult, invalid_value};
use super::{V1, control, recorder};
use crate::httputil::{Body, attachment_disposition, response, set, set_static};
use crate::router::Req;
use crate::state::AppState;

/// Where the logs and the rest are (camera defaults in [`DiagCfg::camera`]).
#[derive(Debug, Clone)]
pub struct DiagCfg {
    /// The supervisor's RAM log directory (`current.log`, `versions.json`).
    pub ram_dir: PathBuf,
    /// The log stores, as `(name in the bundle, directory)`.
    pub stores: Vec<(String, PathBuf)>,
    /// recorderd's activity log.
    pub activity: PathBuf,
    /// The supervisor's control socket (`status`); `None`: not asked.
    pub supervisor: Option<PathBuf>,
    /// The image's release identity.
    pub release: PathBuf,
    /// recorderd's binary (its MD5 identifies lab builds).
    pub recorderd_bin: PathBuf,
}

impl DiagCfg {
    /// The camera: services.toml `[supervisor.log]`.
    pub fn camera() -> DiagCfg {
        DiagCfg {
            ram_dir: "/run/dtt/log".into(),
            stores: vec![
                ("card".into(), "/mnt/mmc/.dtt-logs".into()),
                ("data".into(), "/data/logs".into()),
            ],
            activity: "/data/activity.jsonl".into(),
            supervisor: Some("/run/dtt/supervisor.sock".into()),
            release: "/etc/dtt/release.json".into(),
            recorderd_bin: "/usr/bin/recorderd".into(),
        }
    }

    /// Mock mode: everything under the data directory, so tests can put files there.
    pub fn under(data: &Path) -> DiagCfg {
        let logs = data.join("logs");
        DiagCfg {
            ram_dir: logs.join("ram"),
            stores: vec![
                ("card".into(), logs.join("card")),
                ("data".into(), logs.join("data")),
            ],
            activity: data.join("activity.jsonl"),
            supervisor: None,
            release: data.join("release.json"),
            recorderd_bin: data.join("recorderd"),
        }
    }
}

/// Previous boots in a bundle by default, and at most.
pub const DEFAULT_BOOTS: usize = 3;
pub const MAX_BOOTS: usize = 8;
/// Log bytes (before compression) above which older boots are left out.
pub const MAX_LOG_BYTES: usize = 3 << 20;
/// Activity log entries.
pub const ACTIVITY_LINES: usize = 200;

/// One bundle at a time: it reads and compresses megabytes on a small CPU.
static BUSY: AtomicBool = AtomicBool::new(false);

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// `GET /api/v1/diagnostics?boots=N`.
pub fn bundle(s: &AppState, req: &Req) -> HResult {
    let boots = match req.query.get("boots") {
        "" => DEFAULT_BOOTS,
        b => b
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= MAX_BOOTS)
            .ok_or_else(|| invalid_value(format!("boots must be 0-{MAX_BOOTS}")))?,
    };
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err(
            ApiError::new(503, "busy", "a diagnostics bundle is being made").retry_after(5),
        );
    }
    let _busy = Busy;
    let (name, bytes) = build(s, boots);
    let mut h = HeaderMap::new();
    set_static(&mut h, "content-type", "application/zip");
    set_static(&mut h, "cache-control", "no-store");
    set(
        &mut h,
        hyper::header::CONTENT_DISPOSITION,
        &attachment_disposition(&name),
    );
    Ok(response(StatusCode::OK, h, Body::from_vec(bytes)))
}

/// Builds the bundle: (file name, ZIP bytes).
pub fn build(s: &AppState, boots: usize) -> (String, Vec<u8>) {
    let v1 = &s.v1;
    let cfg = &v1.cfg.diag;
    let now = v1.camera_now();
    let (time_valid, camera_id, clients) = {
        let g = v1.lock();
        (
            v1.time_valid(&g),
            g.identity.camera_id.clone(),
            g.clients.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
        )
    };
    let netd = v1
        .cfg
        .netd_socket
        .as_deref()
        .and_then(|p| ask_json(p, r#"{"v":1,"cmd":"status"}"#));
    let red = redactor(v1, &camera_id, &clients, netd.as_ref());
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let put_json = |files: &mut Vec<(String, Vec<u8>)>, name: &str, mut v: Value| {
        red.json(&mut v);
        files.push((
            name.into(),
            serde_json::to_vec_pretty(&v).unwrap_or_default(),
        ));
    };

    put_json(&mut files, "versions.json", versions(v1, cfg));
    super::events::fresh_blocking(v1);
    put_json(
        &mut files,
        "status.json",
        serde_json::to_value(v1.full_status()).unwrap_or(Value::Null),
    );
    let supervisor = cfg
        .supervisor
        .as_deref()
        .and_then(|p| ask_json(p, r#"{"op":"status"}"#));
    put_json(&mut files, "system.json", system(v1, supervisor));
    if let Some(r) = recorder::of(s) {
        put_json(
            &mut files,
            "recorderd.json",
            recorder::status_detail(r)
                .unwrap_or_else(|| json!({"error": "recorderd did not answer"})),
        );
    }
    if let Some(n) = netd {
        put_json(&mut files, "netd.json", n);
    }
    put_json(&mut files, "settings.json", settings(s));
    {
        let g = v1.lock();
        let items: Vec<Value> = g
            .hub
            .history
            .iter()
            .rev()
            .take(100)
            .rev()
            .cloned()
            .map(|mut v| {
                // The redactor knows only the names of clients paired now, and none under six
                // letters; the kid tells the clients apart.
                if v["kind"] == "client" {
                    v["name"] = "[id]".into();
                }
                v
            })
            .collect();
        drop(g);
        put_json(&mut files, "events.json", json!({ "items": items }));
    }
    if let Some(t) = tail_lines(&cfg.activity, ACTIVITY_LINES, 512 << 10) {
        let out: Vec<String> = t.lines().map(|l| red.json_line(l)).collect();
        files.push((
            "activity.jsonl".into(),
            (out.join("\n") + "\n").into_bytes(),
        ));
    }

    let mut log_bytes = 0;
    let mut notes: Vec<String> = Vec::new();
    if let Ok(t) = std::fs::read(cfg.ram_dir.join("current.log")) {
        let t = red.text(&String::from_utf8_lossy(&t));
        log_bytes += t.len();
        files.push(("logs/current.log".into(), t.into_bytes()));
    } else {
        notes.push(
            "no current.log: the supervisor's log store is off or has not written yet".into(),
        );
    }
    for (store, seq, text) in previous_boots(cfg, boots) {
        if log_bytes + text.len() > MAX_LOG_BYTES {
            notes.push(format!(
                "{store} boot {seq} and older left out: over {} MiB of logs",
                MAX_LOG_BYTES >> 20
            ));
            break;
        }
        let t = red.text(&text);
        log_bytes += t.len();
        files.push((format!("logs/{store}/boot-{seq:05}.log"), t.into_bytes()));
    }

    let stamp = if time_valid {
        dtt_core::time::format_rfc3339(now)
            .replace(['-', ':'], "")
            .replace('T', "-")
            .trim_end_matches('Z')
            .to_owned()
    } else {
        format!("up{}", v1.uptime_s())
    };
    let name = format!("dtt-camera-{stamp}.zip");
    let manifest = json!({
        "format": CAMERA_FORMAT,
        "created": dtt_core::time::format_rfc3339(now),
        "time_valid": time_valid,
        "uptime_s": v1.uptime_s(),
        "api_revision": super::API_REVISION,
        "model": super::MODEL,
        "boots_asked": boots,
        "redaction": "dtt_core::redact (docs/DIAGNOSTICS.md), with the camera's known secrets",
        "known_secrets": red.secret_count(),
        "notes": notes,
        "files": files.iter().map(|(n, b)| json!({"name": n, "bytes": b.len()})).collect::<Vec<_>>(),
    });
    let mut z = ZipWriter::new(now);
    z.add(
        "manifest.json",
        &serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    );
    for (n, b) in &files {
        z.add(n, b);
    }
    (name, z.finish())
}

/// The rules plus what camweb knows to be secret here.
fn redactor(v1: &V1, camera_id: &str, clients: &[String], netd: Option<&Value>) -> Redactor {
    let mut red = Redactor::new();
    let h = {
        let g = v1.lock();
        control::hotspot(v1, &g)
    };
    red.add_secret(&h.passphrase);
    red.add_secret(&h.ssid);
    red.add_secret(camera_id);
    for c in clients {
        red.add_secret(c);
    }
    if let Some(n) = netd {
        red.learn_config(&n.to_string());
    }
    red
}

/// One request line to a Unix socket, its JSON reply (2 s at most).
fn ask_json(path: &Path, req: &str) -> Option<Value> {
    use std::io::{BufRead, BufReader, Write};
    let mut s = std::os::unix::net::UnixStream::connect(path).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(format!("{req}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s.take(1 << 20)).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

fn read_trim(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn md5_hex(p: &Path) -> Option<String> {
    use md5::Digest;
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = md5::Md5::new();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn versions(v1: &V1, cfg: &DiagCfg) -> Value {
    let release = read_trim(&cfg.release)
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    // The supervisor writes the U-Boot variables it may read (it runs as root) at start.
    let boot = read_trim(cfg.ram_dir.join("versions.json"))
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    json!({
        "release": release,
        "camweb": env!("CARGO_PKG_VERSION"),
        "git_rev": option_env!("DTT_GIT_REV").unwrap_or("unknown"),
        "os_version": v1.os_version(),
        "recorder_firmware": v1.dev.fw_version(),
        "recorder": if v1.rec.is_some() { "recorderd" } else { "cardv" },
        "recorderd_md5": md5_hex(&cfg.recorderd_bin),
        "boot": boot,
        "kernel": read_trim("/proc/version"),
        "cmdline": read_trim("/proc/cmdline"),
    })
}

fn meminfo() -> Value {
    let mut m = Map::new();
    if let Some(t) = read_trim("/proc/meminfo") {
        for l in t.lines() {
            if let Some((k, v)) = l.split_once(':')
                && matches!(
                    k,
                    "MemTotal"
                        | "MemFree"
                        | "MemAvailable"
                        | "Buffers"
                        | "Cached"
                        | "Shmem"
                        | "CmaTotal"
                        | "CmaFree"
                )
            {
                m.insert(k.into(), v.trim().into());
            }
        }
    }
    Value::Object(m)
}

fn statvfs(p: &Path) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: statvfs fills the struct we pass for a NUL-terminated path.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as u64;
    Some((st.f_blocks as u64 * f, st.f_bavail as u64 * f))
}

fn card(v1: &V1) -> Value {
    let root = v1.dev.sd_root().to_path_buf();
    let root_s = root.to_string_lossy().into_owned();
    let mount = read_trim("/proc/mounts").and_then(|t| {
        t.lines()
            .find(|l| l.split_whitespace().nth(1) == Some(root_s.as_str()))
            .map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                json!({"device": f.first(), "fs": f.get(2), "options": f.get(3)})
            })
    });
    let (total, free) = statvfs(&root).map_or((None, None), |(t, f)| (Some(t), Some(f)));
    // Name, maker and date only: `serial` and `cid` identify the card.
    let mut dev = Map::new();
    for k in ["name", "manfid", "oemid", "date", "type", "hwrev", "fwrev"] {
        if let Some(v) = read_trim(format!("/sys/block/mmcblk0/device/{k}")) {
            dev.insert(k.into(), v.into());
        }
    }
    json!({"root": root_s, "mount": mount, "total_bytes": total, "free_bytes": free, "device": dev})
}

fn system(v1: &V1, supervisor: Option<Value>) -> Value {
    let mut zones = Map::new();
    for i in 0..4 {
        if let Some(t) = read_trim(format!("/sys/class/thermal/thermal_zone{i}/temp")) {
            zones.insert(format!("zone{i}"), t.into());
        }
    }
    json!({
        "uptime": read_trim("/proc/uptime"),
        "loadavg": read_trim("/proc/loadavg"),
        "memory": meminfo(),
        "temperatures": {
            "soc_c": super::events::soc_temp(),
            "battery_c": super::events::battery_temp(),
            "thermal_zones": zones,
        },
        "card": card(v1),
        "supervisor": supervisor,
    })
}

/// The settings document with only enumerated, boolean and numeric values (an allow-list:
/// free text such as names goes as `[text]`).
fn settings(s: &AppState) -> Value {
    let doc = match control::settings_doc(s) {
        Ok(d) => d,
        Err(e) => return json!({"error": e.code}),
    };
    let schema = doc["schema"].as_array().cloned().unwrap_or_default();
    let mut out = Map::new();
    if let Some(values) = doc["values"].as_object() {
        for (k, v) in values {
            let sc = schema.iter().find(|x| x["id"] == k.as_str());
            let typ = sc.and_then(|x| x["type"].as_str()).unwrap_or("");
            let enumerated = sc.is_some_and(|x| x["options"].is_array());
            let keep = enumerated
                || matches!(
                    typ,
                    "enum" | "bool" | "boolean" | "int" | "integer" | "number" | "range"
                )
                || v.is_boolean()
                || v.is_number();
            out.insert(k.clone(), if keep { v.clone() } else { "[text]".into() });
        }
    }
    json!({ "values": out })
}

/// The last `n` lines of a file, reading at most `max` bytes from its end.
fn tail_lines(p: &Path, n: usize, max: u64) -> Option<String> {
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut b = Vec::new();
    f.read_to_end(&mut b).ok()?;
    let t = String::from_utf8_lossy(&b);
    let mut lines: Vec<&str> = t.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let from = lines.len().saturating_sub(n);
    Some(lines[from..].join("\n"))
}

/// `boot-00012-01.log` → (12, 1) (the supervisor's names, supervisor/src/journal.rs).
fn parse_part(name: &str) -> Option<(u64, u64)> {
    let rest = name.strip_prefix("boot-")?.strip_suffix(".log")?;
    let (s, p) = rest.split_once('-')?;
    Some((s.parse().ok()?, p.parse().ok()?))
}

/// The newest `n` boots of every store before the current one, newest first: (store, boot,
/// the parts joined, with a note where middle parts were rotated out).
fn previous_boots(cfg: &DiagCfg, n: usize) -> Vec<(String, u64, String)> {
    let current: Option<Value> =
        read_trim(cfg.ram_dir.join("state.json")).and_then(|t| serde_json::from_str(&t).ok());
    let mut all: Vec<(String, u64, String)> = Vec::new();
    for (k, (name, dir)) in cfg.stores.iter().enumerate() {
        let cur_seq = current
            .as_ref()
            .filter(|c| c["active"].as_u64() == Some(k as u64))
            .and_then(|c| c["stores"][k]["seq"].as_u64());
        let mut parts: Vec<(u64, u64, PathBuf)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let (s, p) = parse_part(&e.file_name().to_string_lossy())?;
                Some((s, p, e.path()))
            })
            .collect();
        parts.sort();
        let mut seqs: Vec<u64> = parts.iter().map(|p| p.0).collect();
        seqs.dedup();
        for seq in seqs
            .into_iter()
            .rev()
            .filter(|s| Some(*s) != cur_seq)
            .take(n)
        {
            let mut text = String::new();
            let mut prev: Option<u64> = None;
            for (_, p, path) in parts.iter().filter(|x| x.0 == seq) {
                if let Some(q) = prev
                    && *p > q + 1
                {
                    text.push_str(&format!(
                        "[dtt-log: parts {}-{} of this boot were rotated out]\n",
                        q + 1,
                        p - 1
                    ));
                }
                prev = Some(*p);
                text.push_str(&String::from_utf8_lossy(
                    &std::fs::read(path).unwrap_or_default(),
                ));
            }
            all.push((name.clone(), seq, text));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tails_and_parts() {
        let d = std::env::temp_dir().join(format!("camweb-diag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.jsonl");
        std::fs::write(&f, (1..=10).map(|i| format!("{i}\n")).collect::<String>()).unwrap();
        assert_eq!(tail_lines(&f, 3, 1 << 20).unwrap(), "8\n9\n10");
        // A partial first line is dropped when reading from the middle.
        assert_eq!(tail_lines(&f, 100, 6).unwrap(), "9\n10");
        assert_eq!(parse_part("boot-00012-03.log"), Some((12, 3)));
        assert_eq!(parse_part("boot-1.log"), None);

        let cfg = DiagCfg::under(&d);
        let card = &cfg.stores[0].1;
        std::fs::create_dir_all(card).unwrap();
        std::fs::create_dir_all(&cfg.ram_dir).unwrap();
        for (s, p) in [(1, 0), (2, 0), (2, 2), (3, 0)] {
            std::fs::write(
                card.join(format!("boot-{s:05}-{p:02}.log")),
                format!("boot {s} part {p}\n"),
            )
            .unwrap();
        }
        // Boot 3 is the current one: not a previous boot.
        std::fs::write(
            cfg.ram_dir.join("state.json"),
            r#"{"active":0,"stores":[{"seq":3,"part":0,"part_bytes":1}]}"#,
        )
        .unwrap();
        let b = previous_boots(&cfg, 8);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].1, 2);
        assert_eq!(
            b[0].2,
            "boot 2 part 0\n[dtt-log: parts 1-1 of this boot were rotated out]\nboot 2 part 2\n"
        );
        assert_eq!(b[1].1, 1);
        assert_eq!(previous_boots(&cfg, 1).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
