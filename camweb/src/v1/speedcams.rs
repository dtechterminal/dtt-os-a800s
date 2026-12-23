//! Speed cameras (API.md §18, CONTRACTS "Speed cameras"): the list a paired phone pushes, the
//! voice pack that speaks the alerts, and their settings. `speedcamd` reads all three
//! files; camweb is the only writer.
//!
//! - `PUT /api/v1/speedcams` (gzipped `dtt-speedcams` JSON, at most 2 MiB) is gunzipped and
//!   checked as a stream (`dtt_core::speedcams::parse_json`), then stored as
//!   `<dir>/speedcams.bin`: a temp file, fsync, rename, fsync of the directory. The previous
//!   list stays until the new one has passed every check. The same `version` again writes
//!   nothing.
//! - `GET /api/v1/speedcams`: the stored file's summary, or 404 `not_found`.
//! - `PUT /api/v1/speedcams/voice`, `GET /api/v1/speedcams/voice`: a `DTTVOX01` pack with the
//!   speed-camera clips (`dtt_core::speedcams::VOICE_CLIPS`), stored as `<dir>/voice.dttvoice`.
//! - Settings `speedcam_*` ([`IDS`]) through
//!   `GET`/`PATCH /api/v1/settings`, stored as `<dir>/settings.json`.
//!
//! Files are 0640, the directory 0750, so a non-root speedcamd in the directory's group can
//! read them.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use dtt_core::speedcams::{
    self as sc, ListError, MAX_GZIP_BYTES, OVERSPEED_TOLERANCES, REST_MINUTES, SETTING_ALERTS,
    SETTING_OVERSPEED, SETTING_OVERSPEED_TOLERANCE, SETTING_REST, SETTING_SPEAK_WHEN_OFF,
    SETTING_TYPES, SETTING_VOLUME, Settings, Summary, Types, VOICE_CLIPS, VOLUME_STEPS,
};
use dtt_core::voicepack::{self, MAX_PACK_BYTES, PackError};
use hyper::Request;
use hyper::body::Incoming;
use serde_json::{Value, json};

use super::http::{ApiError, HResult, bad_request, internal, ok};
use super::{V1, ctx_of};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// The camera's directory (CONTRACTS "Speed cameras").
pub const DEFAULT_DIR: &str = "/data/speedcams";
/// The settings' group in `GET /api/v1/settings`.
pub const GROUP: &str = "Speed cameras";

type FileKey = (u64, u64, Option<SystemTime>);

fn file_key(p: &Path) -> Option<FileKey> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.ino(), m.modified().ok()))
}

#[derive(Default)]
struct Cache {
    list: Option<(FileKey, Summary)>,
    voice: Option<(FileKey, Option<Value>)>,
}

/// The speed-camera files of one camweb process. One lock serialises reads and writes.
pub struct Speedcams {
    dir: PathBuf,
    cache: Mutex<Cache>,
}

impl Speedcams {
    pub fn new(dir: PathBuf) -> Speedcams {
        Speedcams {
            dir,
            cache: Mutex::new(Cache::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn list_path(&self) -> PathBuf {
        self.dir.join(sc::STORE_FILE)
    }

    fn voice_path(&self) -> PathBuf {
        self.dir.join(sc::VOICE_FILE)
    }

    fn settings_path(&self) -> PathBuf {
        self.dir.join(sc::SETTINGS_FILE)
    }

    /// The stored list's summary (`None`: no list, or a damaged file, which is logged).
    pub fn summary(&self) -> Option<Summary> {
        let mut c = self.lock();
        self.summary_in(&mut c)
    }

    fn summary_in(&self, c: &mut Cache) -> Option<Summary> {
        let p = self.list_path();
        let key = file_key(&p)?;
        if let Some((k, s)) = &c.list
            && *k == key
        {
            return Some(s.clone());
        }
        let s = File::open(&p)
            .and_then(|f| sc::read_summary(&mut io::BufReader::new(f)))
            .map_err(|e| log(&format!("speedcams: {} ignored: {e}", p.display())))
            .ok()?;
        c.list = Some((key, s.clone()));
        Some(s)
    }

    /// Checks a gzipped list in full, then stores it. Returns the summary.
    pub fn install(&self, gz: &[u8]) -> Result<Summary, ListError> {
        let list = sc::parse_json(flate2::read::GzDecoder::new(gz)).map_err(|e| match e {
            // A truncated or corrupt gzip stream surfaces as invalid JSON.
            ListError::Bad(r) if r.starts_with("invalid JSON") && !is_gzip(gz) => {
                ListError::Bad("body is not gzip".into())
            }
            e => e,
        })?;
        let mut c = self.lock();
        if self
            .summary_in(&mut c)
            .is_some_and(|s| s.version == list.summary.version && s.count == list.summary.count)
        {
            return Ok(list.summary);
        }
        let bytes = sc::encode_store(&list);
        write_atomic(&self.dir, &self.list_path(), &bytes)
            .map_err(|e| ListError::Bad(format!("io: {e}")))?;
        c.list = file_key(&self.list_path()).map(|k| (k, list.summary.clone()));
        log(&format!(
            "speedcams: list {} stored ({} cameras, {} bytes)",
            list.summary.version,
            list.summary.count,
            bytes.len()
        ));
        Ok(list.summary)
    }

    /// `GET /api/v1/speedcams/voice`.
    pub fn voice_document(&self) -> Value {
        let mut c = self.lock();
        let active = self.voice_in(&mut c);
        json!({"active": active, "required": VOICE_CLIPS, "max_bytes": MAX_PACK_BYTES})
    }

    fn voice_in(&self, c: &mut Cache) -> Value {
        let p = self.voice_path();
        let Some(key) = file_key(&p) else {
            c.voice = None;
            return Value::Null;
        };
        if let Some((k, v)) = &c.voice
            && *k == key
        {
            return v.clone().unwrap_or(Value::Null);
        }
        let desc = std::fs::read(&p)
            .map_err(|e| e.to_string())
            .and_then(|b| {
                voicepack::parse_with(&b, VOICE_CLIPS)
                    .map_err(|e| e.reason())
                    .map(|pk| describe(&pk))
            })
            .map_err(|r| log(&format!("speedcams: voice pack ignored: {r}")))
            .ok();
        c.voice = Some((key, desc.clone()));
        desc.unwrap_or(Value::Null)
    }

    /// Checks a speed-camera voice pack in full, then stores it.
    pub fn install_voice(&self, pack: &[u8]) -> Result<Value, ApiError> {
        let parsed = voicepack::parse_with(pack, VOICE_CLIPS).map_err(pack_error)?;
        let mut c = self.lock();
        let cur = self.voice_in(&mut c);
        if cur.get("id").and_then(Value::as_str) != Some(parsed.id.as_str()) {
            write_atomic(&self.dir, &self.voice_path(), pack)
                .map_err(|e| internal(format!("speedcam voice pack: {e}")))?;
            c.voice = None;
            log(&format!(
                "speedcams: voice pack {} ({}) stored",
                parsed.header.label, parsed.id
            ));
        }
        drop(c);
        Ok(self.voice_document())
    }

    /// The current settings (defaults when there is no file).
    pub fn settings(&self) -> Settings {
        std::fs::read(self.settings_path())
            .map(|b| Settings::from_json(&b))
            .unwrap_or_default()
    }

    /// Writes the settings when they changed.
    pub fn set_settings(&self, s: Settings) -> io::Result<()> {
        let _g = self.lock();
        if self.settings() == s && self.settings_path().exists() {
            return Ok(());
        }
        let b = serde_json::to_vec(&s).map_err(io::Error::other)?;
        write_atomic(&self.dir, &self.settings_path(), &b)
    }

    /// Factory reset: the list, the voice pack and the settings go.
    pub fn erase(&self) {
        let mut c = self.lock();
        for p in [self.list_path(), self.voice_path(), self.settings_path()] {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => log(&format!("speedcams: removing {}: {e}", p.display())),
            }
        }
        *c = Cache::default();
        if let Ok(d) = File::open(&self.dir) {
            let _ = d.sync_all();
        }
    }
}

fn is_gzip(b: &[u8]) -> bool {
    b.len() >= 2 && b[0] == 0x1f && b[1] == 0x8b
}

fn describe(p: &voicepack::Pack) -> Value {
    json!({"id": p.id, "language": p.header.language, "label": p.header.label,
           "clips": p.header.clips.len()})
}

/// Temp file, fsync, rename, fsync the directory. 0640 files in a 0750 directory.
fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    if !dir.is_dir() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o750)
            .create(dir)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp"));
    let res = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o640)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn list_error(e: ListError) -> ApiError {
    match e {
        ListError::TooLarge(r) => ApiError::new(413, "too_large", r),
        ListError::Bad(r) if r.starts_with("io: ") => internal(r),
        ListError::Bad(r) => ApiError::new(400, "bad_speedcams", format!("list refused: {r}"))
            .details(json!({ "reason": r })),
    }
}

fn pack_error(e: PackError) -> ApiError {
    if e == PackError::TooLarge {
        return ApiError::new(
            413,
            "too_large",
            format!("a voice pack is at most {MAX_PACK_BYTES} bytes"),
        );
    }
    let reason = e.reason();
    ApiError::new(
        400,
        "bad_voice_pack",
        format!("voice pack refused: {reason}"),
    )
    .details(json!({ "reason": reason }))
}

// ---------------------------------------------------------------- settings

/// The settings' schema entries (API.md §10.1), in the order they are shown.
pub fn schema() -> Vec<Value> {
    let volume: Vec<Value> = VOLUME_STEPS
        .iter()
        .map(|v| {
            let label = if *v == 0 {
                "Screen only".to_string()
            } else {
                format!("{v} %")
            };
            json!({"value": v.to_string(), "label": label})
        })
        .collect();
    let types: Vec<Value> = Types::OPTIONS
        .iter()
        .map(|(_, v, l)| json!({"value": v, "label": l}))
        .collect();
    let tolerance: Vec<Value> = OVERSPEED_TOLERANCES
        .iter()
        .map(|v| {
            let label = if *v == 0 {
                "At the limit".to_string()
            } else {
                format!("{v} km/h over")
            };
            json!({"value": v.to_string(), "label": label})
        })
        .collect();
    let rest: Vec<Value> = std::iter::once(json!({"value": "OFF", "label": "Off"}))
        .chain(
            REST_MINUTES
                .iter()
                .map(|m| json!({"value": m.to_string(), "label": format!("After {m} minutes")})),
        )
        .collect();
    vec![
        json!({"id": SETTING_ALERTS, "group": GROUP, "label": "Speed camera alerts",
               "help": "Announce speed cameras ahead through the camera's speaker and show them on its screen.",
               "type": "enum", "options": [{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}],
               "apply": "live"}),
        json!({"id": SETTING_VOLUME, "group": GROUP, "label": "Alert volume",
               "help": "Never louder than the camera's speaker volume. With the speaker off, alerts are on the screen only unless \"Speak alerts with the speaker off\" is on.",
               "type": "enum", "options": volume, "apply": "live"}),
        json!({"id": SETTING_SPEAK_WHEN_OFF, "group": GROUP, "label": "Speak alerts with the speaker off",
               "help": "When the camera's speaker is off, speed camera alerts are still spoken, quietly: at the Low speaker level, or the alert volume if that is lower. The speaker setting stays off.",
               "type": "enum", "options": [{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}],
               "apply": "live"}),
        json!({"id": SETTING_TYPES, "group": GROUP, "label": "Cameras to announce",
               "type": "enum", "options": types, "apply": "live"}),
        json!({"id": SETTING_OVERSPEED, "group": GROUP, "label": "Warn when too fast",
               "help": "Near a camera whose speed limit is known, the camera warns on its screen and by voice while you drive over that limit.",
               "type": "enum", "options": [{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}],
               "apply": "live"}),
        json!({"id": SETTING_OVERSPEED_TOLERANCE, "group": GROUP, "label": "Too fast starts at",
               "help": "How far over the camera's limit you can be before the warning.",
               "type": "enum", "options": tolerance, "apply": "live"}),
        json!({"id": SETTING_REST, "group": GROUP, "label": "Break reminder",
               "help": "Reminds you to take a break after this much driving. A stop of 15 minutes starts the count again, and so does switching the camera off.",
               "type": "enum", "options": rest, "apply": "live"}),
    ]
}

/// The settings' current values.
pub fn values(s: &Settings) -> [(&'static str, String); 7] {
    let on_off = |b: bool| if b { "ON" } else { "OFF" }.to_string();
    [
        (SETTING_ALERTS, on_off(s.alerts)),
        (SETTING_VOLUME, s.volume.to_string()),
        (SETTING_SPEAK_WHEN_OFF, on_off(s.speak_when_speaker_off)),
        (SETTING_TYPES, s.types.name().into()),
        (SETTING_OVERSPEED, on_off(s.overspeed)),
        (
            SETTING_OVERSPEED_TOLERANCE,
            s.overspeed_tolerance.to_string(),
        ),
        (
            SETTING_REST,
            if s.rest_min == 0 {
                "OFF".into()
            } else {
                s.rest_min.to_string()
            },
        ),
    ]
}

/// The settings' ids.
pub const IDS: [&str; 7] = [
    SETTING_ALERTS,
    SETTING_VOLUME,
    SETTING_SPEAK_WHEN_OFF,
    SETTING_TYPES,
    SETTING_OVERSPEED,
    SETTING_OVERSPEED_TOLERANCE,
    SETTING_REST,
];

/// Whether `id` is one of these settings.
pub fn is_setting(id: &str) -> bool {
    IDS.contains(&id)
}

/// Checks one value; `Err` is the message of an `invalid_value` error.
pub fn validate(id: &str, val: &str) -> Result<(), &'static str> {
    let good = match id {
        SETTING_ALERTS | SETTING_SPEAK_WHEN_OFF | SETTING_OVERSPEED => val == "ON" || val == "OFF",
        SETTING_OVERSPEED_TOLERANCE => OVERSPEED_TOLERANCES.iter().any(|v| v.to_string() == val),
        SETTING_REST => val == "OFF" || REST_MINUTES.iter().any(|v| v.to_string() == val),
        SETTING_VOLUME => VOLUME_STEPS.iter().any(|v| v.to_string() == val),
        SETTING_TYPES => Types::parse(val).is_some(),
        _ => false,
    };
    if good {
        Ok(())
    } else {
        Err("not one of the options")
    }
}

/// Applies validated values.
pub fn apply(v1: &V1, changes: &[(&str, String)]) -> io::Result<()> {
    let mut s = v1.speedcams.settings();
    for (id, val) in changes {
        match *id {
            SETTING_ALERTS => s.alerts = val == "ON",
            SETTING_VOLUME => s.volume = val.parse().unwrap_or(s.volume),
            SETTING_TYPES => s.types = Types::parse(val).unwrap_or(s.types),
            SETTING_SPEAK_WHEN_OFF => s.speak_when_speaker_off = val == "ON",
            SETTING_OVERSPEED => s.overspeed = val == "ON",
            SETTING_OVERSPEED_TOLERANCE => {
                s.overspeed_tolerance = val.parse().unwrap_or(s.overspeed_tolerance);
            }
            // "OFF" is no number: 0, off.
            SETTING_REST => s.rest_min = val.parse().unwrap_or(0),
            _ => {}
        }
    }
    v1.speedcams.set_settings(s)
}

// ---------------------------------------------------------------- handlers

/// Reads a body of at most `max` bytes (drained up to 4× before giving up), then checks its
/// signed hash. `None` when it was over `max`.
async fn read_body(
    req: Request<Incoming>,
    max: usize,
    wait: Duration,
) -> Result<Option<Vec<u8>>, ApiError> {
    let ctx = ctx_of(&req);
    let hint = super::http::hdr(req.headers(), "content-length")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(hint.min(max));
    let mut total = 0usize;
    let mut body = req.into_body();
    while let Some(data) = super::auth::next_data(&mut body, wait).await? {
        total += data.len();
        if total > max {
            buf = Vec::new();
            if total > 4 * max {
                break;
            }
            continue;
        }
        buf.extend_from_slice(&data);
    }
    if total > max {
        return Ok(None);
    }
    if let Some(v) = &ctx.verified {
        v.check_body(&dtt_core::encoding::sha256(&buf))
            .map_err(ApiError::from)?;
    }
    Ok(Some(buf))
}

/// `GET /api/v1/speedcams`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    s.v1.need("speedcams")?;
    match s.v1.speedcams.summary() {
        Some(sum) => ok(&sum),
        None => Err(super::http::not_found("no speed-camera list")),
    }
}

/// `PUT /api/v1/speedcams` (body: gzipped JSON, `Content-Type: application/gzip`).
pub fn install(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("speedcams")?;
        let ct = super::http::hdr(req.headers(), "content-type")
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        if ct != "application/gzip" && ct != "application/x-gzip" {
            return Err(bad_request("Content-Type must be application/gzip"));
        }
        let Some(buf) = read_body(req, MAX_GZIP_BYTES, s.v1.body_wait()).await? else {
            return Err(ApiError::new(
                413,
                "too_large",
                format!("a list is at most {MAX_GZIP_BYTES} bytes gzipped"),
            ));
        };
        let st = s.clone();
        let sum = tokio::task::spawn_blocking(move || st.v1.speedcams.install(&buf))
            .await
            .map_err(|_| internal("internal error"))?
            .map_err(list_error)?;
        ok(&sum)
    })
}

/// `GET /api/v1/speedcams/voice`.
pub fn voice_status(s: &AppState, _: &Req) -> HResult {
    s.v1.need("speedcams")?;
    ok(&s.v1.speedcams.voice_document())
}

/// `PUT /api/v1/speedcams/voice` (body: the pack).
pub fn voice_install(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("speedcams")?;
        let Some(buf) = read_body(req, MAX_PACK_BYTES, s.v1.body_wait()).await? else {
            return Err(pack_error(PackError::TooLarge));
        };
        let st = s.clone();
        let doc = tokio::task::spawn_blocking(move || st.v1.speedcams.install_voice(&buf))
            .await
            .map_err(|_| internal("internal error"))??;
        ok(&doc)
    })
}

/// Gzips `b` (tests).
#[cfg(test)]
fn gz(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b).unwrap();
    e.finish().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "camweb-sc-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        d.join("speedcams")
    }

    fn doc(version: &str, cams: &str) -> Vec<u8> {
        gz(format!(
            r#"{{"format":"dtt-speedcams","v":1,"version":"{version}","fetched_at":"2026-12-20T06:00:00Z","sources":[],"cameras":[{cams}]}}"#
        )
        .as_bytes())
    }

    const CAM: &str = r#"{"id":"a","lat":12.97,"lon":77.59,"type":"speed_fixed","limit_kmh":60,"bearing_deg":null,"bidirectional":true,"layer":"govt"}"#;

    #[test]
    fn install_keeps_the_old_list_until_the_new_one_passes() {
        let s = Speedcams::new(dir());
        assert!(s.summary().is_none());
        let sum = s.install(&doc("v1", CAM)).unwrap();
        assert_eq!((sum.version.as_str(), sum.count), ("v1", 1));
        let mtime = std::fs::metadata(s.list_path())
            .unwrap()
            .modified()
            .unwrap();
        // Same version: nothing is written.
        std::thread::sleep(std::time::Duration::from_millis(20));
        s.install(&doc("v1", CAM)).unwrap();
        assert_eq!(
            std::fs::metadata(s.list_path())
                .unwrap()
                .modified()
                .unwrap(),
            mtime
        );
        // A bad list leaves v1 in place.
        let bad = doc("v2", &CAM.replace("12.97", "99"));
        let e = s.install(&bad).unwrap_err();
        assert!(e.reason().contains("lat out of range"), "{e:?}");
        assert_eq!(s.summary().unwrap().version, "v1");
        assert_eq!(
            s.install(b"{not gzip").unwrap_err().reason(),
            "body is not gzip"
        );
        let mut trunc = doc("v3", CAM);
        trunc.truncate(trunc.len() / 2);
        assert!(s.install(&trunc).is_err());
        assert_eq!(s.summary().unwrap().version, "v1");
        let sum = s
            .install(&doc(
                "v2",
                &format!("{CAM},{}", CAM.replace("\"a\"", "\"b\"")),
            ))
            .unwrap();
        assert_eq!(sum.count, 2);
        assert_eq!(s.summary().unwrap().version, "v2");
        let st = sc::read_store(&mut File::open(s.list_path()).unwrap()).unwrap();
        assert_eq!(st.cameras.len(), 2);
        // No temp files left behind.
        let names: Vec<_> = std::fs::read_dir(s.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![sc::STORE_FILE.to_string()]);
        s.erase();
        assert!(s.summary().is_none());
    }

    #[test]
    fn settings_round_trip() {
        let s = Speedcams::new(dir());
        assert_eq!(s.settings(), Settings::default());
        let mut n = s.settings();
        n.volume = 30;
        n.types = Types::NoMobile;
        s.set_settings(n).unwrap();
        assert_eq!(s.settings(), n);
        assert!(validate(SETTING_VOLUME, "30").is_ok());
        assert!(validate(SETTING_VOLUME, "35").is_err());
        assert!(validate(SETTING_TYPES, "SPEED_ONLY").is_ok());
        assert!(validate(SETTING_ALERTS, "on").is_err());
        assert_eq!(values(&n)[1], (SETTING_VOLUME, "30".to_string()));
        assert_eq!(
            values(&n)[2],
            (SETTING_SPEAK_WHEN_OFF, "OFF".to_string()),
            "off by default"
        );
        assert!(validate(SETTING_SPEAK_WHEN_OFF, "ON").is_ok());
        assert!(validate(SETTING_SPEAK_WHEN_OFF, "on").is_err());
        assert!(validate(SETTING_SPEAK_WHEN_OFF, "true").is_err());
        assert!(validate(SETTING_OVERSPEED, "ON").is_ok());
        assert!(validate(SETTING_OVERSPEED_TOLERANCE, "10").is_ok());
        assert!(validate(SETTING_OVERSPEED_TOLERANCE, "7").is_err());
        assert!(validate(SETTING_REST, "OFF").is_ok());
        assert!(validate(SETTING_REST, "120").is_ok());
        assert!(validate(SETTING_REST, "0").is_err());
        assert_eq!(schema().len(), IDS.len());
        // Every id in the schema is one of ours, in the order of `IDS`.
        let ids: Vec<_> = schema().iter().map(|e| e["id"].clone()).collect();
        assert_eq!(ids, IDS.map(Value::from).to_vec());
    }

    #[test]
    fn voice_pack_install_and_refusal() {
        let s = Speedcams::new(dir());
        assert_eq!(s.voice_document()["active"], Value::Null);
        let clip = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/clips/en/digit_1.wav"
        ))
        .unwrap();
        let clips: Vec<(String, Vec<u8>)> = VOICE_CLIPS
            .iter()
            .map(|id| (id.to_string(), clip.clone()))
            .collect();
        let pack = voicepack::build_with("en", "Test", "test", &clips, VOICE_CLIPS).unwrap();
        let d = s.install_voice(&pack).unwrap();
        assert_eq!(d["active"]["id"], voicepack::sha256_hex(&pack));
        assert_eq!(d["active"]["clips"], VOICE_CLIPS.len());
        // The prompt pack is not a speed-camera pack.
        let prompts = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/packs/en.dttvoice"
        ))
        .unwrap();
        let e = s.install_voice(&prompts).unwrap_err();
        assert_eq!(e.code, "bad_voice_pack");
        assert_eq!(
            s.voice_document()["active"]["id"],
            voicepack::sha256_hex(&pack)
        );
    }
}
