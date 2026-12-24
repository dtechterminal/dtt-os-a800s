//! Maps and the route (API.md §20, docs/NAVIGATION.md): `/api/v1/nav/*`, feature `nav`.
//!
//! camweb keeps the map packs on the card (`<card>/.dtt-maps/<id>.dttmap`) and the route being
//! driven in memory (`/tmp/nav/route.bin`). It never draws, matches or speaks: navd, the
//! navigation add-on, does, for the shell and speedcamd, which says where the drive stands
//! (`guidance`, from its file in RAM).
//!
//! - **An add-on.** navd is not in the firmware. Until it is installed (`addon` in the
//!   document) no map and no route is taken: 409 `addon_missing`. The app installs it like an
//!   update (update.rs, `addon=1`). The switch for guidance may be on without it: it is the
//!   owner's wish, and after an update of the firmware the app reads there that it is to
//!   install the new release's add-on.
//!
//! - **The card is not written while the car moves.** An upload or a removal asks the GPS mux
//!   for the speed first (`409 moving` at 2 m/s and up). Without a mux or a fix the car counts
//!   as standing.
//! - **Nothing from outside is trusted.** A pack arrives in signed chunks of at most 4 MiB
//!   into one temporary file, is then read back whole by navd (header, every section's CRC-32,
//!   its id) and only then gets its name. A route is decoded, must name a pack that is there
//!   and must be drivable on it (navd again) before it is stored.
//! - **Privacy.** A route says where the owner drives: it is kept in RAM only, never logged,
//!   and not part of the diagnostics report. The log gets sizes, never names or ids.

use std::collections::HashMap;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

use dtt_core::encoding::is_lower_hex;
use dtt_nav::format::Header;
use dtt_nav::reader::{FileSource, header_of};
use dtt_navd::client::Navd;
use hyper::Request;
use hyper::body::Incoming;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::http::{ApiError, HResult, internal, invalid_value, not_found, ok};
use super::{V1, auth, ctx_of};
use crate::logx::log;
use crate::mapstore::{self, Chunk, DIR, PART, Store};
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// The route on the camera.
pub const ROUTE_FILE: &str = "/tmp/nav/route.bin";
/// The GPS mux on the camera.
pub const GPS_SOCKET: &str = "/tmp/gps.sock";
/// All packs together while cardv records: it allows 500 MB of files that are not its own, and
/// the rest of DTT OS needs about 250 MB of that (docs/NAVIGATION.md "Map packs").
pub const CAP_CARDV: u64 = 192 << 20;
/// All packs together with recorderd.
pub const CAP_RECORDERD: u64 = 2 << 30;
/// One chunk of an upload.
pub const MAX_CHUNK: u64 = 4 << 20;
/// A route's bytes at most.
pub const MAX_ROUTE_BYTES: usize = 44 + 4 * dtt_nav::session::MAX_EDGES;
/// From this speed the car moves, m/s.
pub const MOVING_MPS: f64 = 2.0;
/// Files looked at in the folder.
const MAX_FILES: usize = 64;
/// Left free on the card after an upload.
const CARD_MARGIN: u64 = 8 << 20;
const EXT: &str = "dttmap";

/// Where things are.
#[derive(Debug, Clone)]
pub struct Cfg {
    /// The route file ([`ROUTE_FILE`]; under the data directory in mock mode).
    pub route_file: PathBuf,
    /// The GPS mux (`None`: nobody to ask, the car counts as standing).
    pub gps_socket: Option<PathBuf>,
    /// All packs together (`None`: [`CAP_CARDV`] or [`CAP_RECORDERD`]).
    pub max_bytes: Option<u64>,
    /// Who writes the card: on the camera only root may, so `camweb mapstore` does
    /// ([`crate::mapstore`]).
    pub store: Store,
    /// The follower's `nav` section (speedcamd's `/tmp/nav-follow/guidance.json`).
    pub guidance_file: PathBuf,
    /// The navigation add-on.
    pub navd: Navd,
    /// Its program: installed or not (`None`: always, mock mode).
    pub navd_file: Option<PathBuf>,
}

impl Cfg {
    /// The camera's.
    pub fn camera() -> Cfg {
        Cfg {
            route_file: ROUTE_FILE.into(),
            gps_socket: Some(GPS_SOCKET.into()),
            max_bytes: None,
            store: Store::Service {
                socket: mapstore::SOCKET.into(),
                supervisor: Some(super::performance::SUPERVISOR_SOCKET.into()),
            },
            guidance_file: GUIDANCE_FILE.into(),
            navd: Navd::camera(Some(super::performance::SUPERVISOR_SOCKET.into())),
            navd_file: Some(dtt_navd::client::installed_file("/pkg".as_ref())),
        }
    }

    /// Mock mode: under the data directory, no GPS, no navd ([`Cfg::navd_here`]).
    pub fn under(data_dir: &Path) -> Cfg {
        Cfg {
            route_file: data_dir.join("nav").join("route.bin"),
            gps_socket: None,
            max_bytes: None,
            store: Store::Direct,
            guidance_file: data_dir.join("nav").join("guidance.json"),
            navd: Navd::camera(None),
            navd_file: None,
        }
    }

    /// navd in this process, on the packs of the card at `sd_root` (mock mode, tests).
    #[cfg(feature = "mock-navd")]
    pub fn navd_here(&mut self, sd_root: &Path) {
        self.navd = Navd::Here(dtt_navd::server::Cfg::new(sd_root.join(DIR)));
    }
}

#[derive(Clone)]
struct Upload {
    id: String,
    size: u64,
    received: u64,
    /// `receiving`, `verifying` or `failed`.
    state: &'static str,
    error: Option<&'static str>,
}

#[derive(Clone)]
struct PackInfo {
    id: String,
    doc: Value,
}

#[derive(Default)]
struct State {
    upload: Option<Upload>,
    writing: bool,
    /// Headers already read, by file: (length, modified, what it is).
    seen: HashMap<PathBuf, (u64, u64, Option<PackInfo>)>,
}

/// A fix of the GPS, as far as this module needs it.
#[derive(Clone, Copy)]
struct Fix {
    lat: f64,
    lon: f64,
    speed_mps: f64,
    course: Option<f64>,
}

/// The last answer of the GPS: when, and the fix if there was one.
#[derive(Default)]
struct Speed {
    last: Option<(Instant, Option<Fix>)>,
    asking: bool,
}

/// The upload in progress and what was read before.
#[derive(Default)]
pub struct Nav {
    state: Mutex<State>,
    speed: Arc<Mutex<Speed>>,
}

impl Nav {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn dir(v1: &V1) -> PathBuf {
    v1.dev.sd_root().join(DIR)
}

fn cap(v1: &V1) -> u64 {
    v1.cfg
        .nav
        .max_bytes
        .unwrap_or(if v1.cfg.recorderd.is_some() {
            CAP_RECORDERD
        } else {
            CAP_CARDV
        })
}

fn short(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn describe(h: &Header, bytes: u64) -> PackInfo {
    let r = |v: f64| (v * 1e5).round() / 1e5;
    PackInfo {
        id: h.id_hex(),
        doc: json!({
            "id": h.id_hex(),
            "name": short(&h.name, 80),
            "credit": short(&h.credit, 120),
            "bytes": bytes,
            "built": h.built_unix,
            "data": (h.data_unix != 0).then_some(h.data_unix),
            "bbox": [r(h.min.lon()), r(h.min.lat()), r(h.max.lon()), r(h.max.lat())],
        }),
    }
}

/// One file of the folder.
struct Entry {
    path: PathBuf,
    bytes: u64,
    pack: Option<PackInfo>,
}

/// The folder's files (at most [`MAX_FILES`]); headers are read once per file and change.
fn entries(v1: &V1) -> Vec<Entry> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir(v1)) else {
        v1.nav.lock().seen.clear();
        return out;
    };
    let mut files: Vec<(PathBuf, u64, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let at = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            m.is_file().then(|| (e.path(), m.len(), at.as_secs()))
        })
        .take(MAX_FILES)
        .collect();
    files.sort();
    let mut seen = std::mem::take(&mut v1.nav.lock().seen);
    seen.retain(|p, _| files.iter().any(|f| &f.0 == p));
    for (path, bytes, at) in files {
        let is_pack = path.extension().is_some_and(|e| e == EXT);
        let known = seen
            .get(&path)
            .filter(|k| k.0 == bytes && k.1 == at)
            .map(|k| k.2.clone());
        let pack = match known {
            Some(p) => p,
            None if is_pack => {
                let p = FileSource::open(&path)
                    .ok()
                    .and_then(|mut f| header_of(&mut f).ok())
                    .map(|h| describe(&h, bytes));
                seen.insert(path.clone(), (bytes, at, p.clone()));
                p
            }
            None => None,
        };
        out.push(Entry { path, bytes, pack });
    }
    v1.nav.lock().seen = seen;
    out
}

fn find<'a>(all: &'a [Entry], id: &str) -> Option<&'a Entry> {
    all.iter()
        .find(|e| e.pack.as_ref().is_some_and(|p| p.id == id))
}

/// What the stored route is, from its first bytes: the pack and the number of edges.
fn route_summary(v1: &V1) -> Option<Value> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(&v1.cfg.nav.route_file).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = [0u8; 40];
    f.read_exact(&mut head).ok()?;
    if &head[..8] != b"DTTRTE01" || len > MAX_ROUTE_BYTES as u64 {
        return None;
    }
    let n = u32::from_le_bytes([head[36], head[37], head[38], head[39]]);
    (len == 44 + 4 * u64::from(n)).then(|| {
        json!({
            "pack": dtt_core::encoding::hex(&head[8..24]),
            "edges": n,
            "ms": u32::from_le_bytes([head[32], head[33], head[34], head[35]]),
        })
    })
}

/// Where the follower writes its `nav` section (speedcam::guide, RAM).
pub const GUIDANCE_FILE: &str = "/tmp/nav-follow/guidance.json";
/// The follower writes it again every 5 s at least; older than this, nothing follows the route.
const GUIDANCE_FRESH_S: u64 = 15;

/// The follower's section, checked field by field: the file is another process's.
fn guidance(v1: &V1) -> Option<Value> {
    use std::io::Read as _;
    let f = std::fs::File::open(&v1.cfg.nav.guidance_file).ok()?;
    let m = f.metadata().ok()?;
    let age = m.modified().ok()?.elapsed().unwrap_or_default();
    if m.len() > 4096 || age.as_secs() > GUIDANCE_FRESH_S {
        return None;
    }
    let mut text = String::new();
    f.take(4096).read_to_string(&mut text).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let state = v["state"].as_str()?;
    if !["on", "off", "arrived", "lost"].contains(&state) {
        return None;
    }
    let num = |k: &str| {
        v[k].as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(0.0)
    };
    let mut out = json!({
        "state": state,
        "route": v["route"].as_u64().unwrap_or(0),
        "left_m": num("left_m").round(),
        "left_s": num("left_s").round(),
    });
    if let Some(turn) = v["turn"]
        .as_str()
        .filter(|t| t.len() <= 16 && t.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
    {
        out["turn"] = json!(turn);
        out["exit"] = json!(v["exit"].as_u64().unwrap_or(0).min(99));
        out["dist_m"] = json!(num("dist_m").round());
        let road: String = v["road"]
            .as_str()
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        out["road"] = json!(road);
    }
    Some(out)
}

/// Whether the navigation add-on is on the camera.
pub fn installed(v1: &V1) -> bool {
    v1.cfg.nav.navd_file.as_ref().is_none_or(|f| f.is_file())
}

/// 409 `addon_missing` without it.
pub fn need_addon(v1: &V1) -> Result<(), ApiError> {
    if installed(v1) {
        Ok(())
    } else {
        Err(ApiError::new(
            409,
            "addon_missing",
            "navigation is not installed on the camera",
        ))
    }
}

/// The switch for route guidance: `ON` or `OFF`, off by default. Maps and the compass are not
/// under it. While it is off no route is taken, so the follower has nothing to do.
pub const SETTING: &str = "route_guidance";

/// The setting's schema entry (API.md §10.1).
pub fn schema() -> Value {
    json!({
        "id": SETTING, "group": "Navigation", "label": "Route guidance",
        "help": "The camera follows a route you send from the app: turns on its screen, and spoken through its speaker.",
        "type": "enum", "options": [{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}],
        "apply": "live",
    })
}

/// Whether the owner has guidance on.
pub fn guidance_on(v1: &V1) -> bool {
    v1.lock().prefs.route_guidance
}

/// Switches guidance. Off ends the route being driven.
pub fn set_guidance(v1: &V1, on: bool) -> io::Result<()> {
    v1.lock().prefs.route_guidance = on;
    v1.save_prefs();
    if on { Ok(()) } else { remove_route(v1) }
}

fn document(v1: &V1) -> Value {
    let all = entries(v1);
    let mut packs: Vec<&PackInfo> = Vec::new();
    for e in &all {
        if let Some(p) = &e.pack
            && !packs.iter().any(|q| q.id == p.id)
        {
            packs.push(p);
        }
    }
    let used: u64 = all.iter().map(|e| e.bytes).sum();
    let listed: u64 = all
        .iter()
        .filter(|e| e.pack.is_some())
        .map(|e| e.bytes)
        .sum();
    let card = v1.dev.sd_mounted();
    let at = fix(v1);
    let route = route_summary(v1);
    let upload = v1.nav.lock().upload.clone().map(|u| {
        json!({
            "id": u.id, "size": u.size, "received_bytes": u.received,
            "state": u.state, "error": u.error,
        })
    });
    json!({
        "packs": packs.iter().map(|p| p.doc.clone()).collect::<Vec<_>>(),
        "max_bytes": cap(v1),
        "used_bytes": used,
        "other_bytes": used - listed,
        "free_bytes": card
            .then(|| crate::sys::sd_free_bytes(v1.dev.sd_root()).ok().map(|f| f.0))
            .flatten(),
        "card": card,
        "chunk_bytes": MAX_CHUNK,
        "route_edges": dtt_nav::session::MAX_EDGES,
        "moving": at.map(|f| f.speed_mps >= MOVING_MPS),
        // For the phone to start a route from. To the paired phone only, like the status's
        // own `gps` section; never logged.
        "position": at.map(|f| json!({
            "lat": f.lat, "lon": f.lon, "speed_mps": (f.speed_mps * 10.0).round() / 10.0,
            "course_deg": f.course,
        })),
        "upload": upload,
        "addon": installed(v1),
        "guidance_on": guidance_on(v1),
        // The follower's `nav` section (docs/NAVIGATION.md "Camera processes"), to the paired
        // phone only; never logged. Null while nothing follows a route.
        "guidance": route.as_ref().and_then(|_| guidance(v1)),
        "route": route,
    })
}

// ------------------------------------------------------------------ moving

/// One answer from the GPS mux: the fix, `None` without one or without a mux.
fn ask_gps(sock: &Path) -> Option<Fix> {
    let mut s = UnixStream::connect(sock).ok()?;
    s.write_all(b"subscribe\n").ok()?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    let until = Instant::now() + Duration::from_millis(2500);
    // A line of NMEA is 82 bytes; a mux that sends anything else is not read for long.
    let mut r = io::BufReader::with_capacity(512, io::Read::take(s, 16 * 1024));
    let mut asm = perf::nmea::Assembler::default();
    let mut line = String::new();
    while Instant::now() < until {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) => {
                if let Some(fix) = asm.push(&line) {
                    return match (fix.valid, fix.lat, fix.lon) {
                        (true, Some(lat), Some(lon)) => Some(Fix {
                            lat,
                            lon,
                            speed_mps: fix.speed_mps,
                            course: fix.heading_deg,
                        }),
                        _ => None,
                    };
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    }
    None
}

/// Whether the car moves. An answer is used for 2 s; up to 10 s old it is still used while a
/// new one is fetched on the side, so an upload does not wait for the GPS at every chunk.
fn moving(v1: &V1) -> Option<bool> {
    fix(v1).map(|f| f.speed_mps >= MOVING_MPS)
}

/// Where the car is, as [`moving`] knows it.
fn fix(v1: &V1) -> Option<Fix> {
    let sock = v1.cfg.nav.gps_socket.as_ref()?;
    let speed = &v1.nav.speed;
    let lock = || speed.lock().unwrap_or_else(|e| e.into_inner());
    let (age, last) = match lock().last {
        Some((at, m)) => (at.elapsed(), m),
        None => (Duration::MAX, None),
    };
    if age < Duration::from_secs(2) {
        return last;
    }
    if age < Duration::from_secs(10) {
        let mut g = lock();
        if !g.asking {
            g.asking = true;
            drop(g);
            let (speed, sock) = (speed.clone(), sock.clone());
            std::thread::spawn(move || {
                let m = ask_gps(&sock);
                let mut g = speed.lock().unwrap_or_else(|e| e.into_inner());
                g.last = Some((Instant::now(), m));
                g.asking = false;
            });
        }
        return last;
    }
    let m = ask_gps(sock);
    lock().last = Some((Instant::now(), m));
    m
}

fn standing(v1: &V1) -> Result<(), ApiError> {
    if moving(v1) == Some(true) {
        return Err(
            ApiError::new(409, "moving", "the card is not written while the car moves")
                .retry_after(10),
        );
    }
    Ok(())
}

fn card(v1: &V1) -> Result<(), ApiError> {
    if v1.dev.sd_mounted() {
        Ok(())
    } else {
        Err(ApiError::new(503, "sd_missing", "no SD card").retry_after(10))
    }
}

// ------------------------------------------------------------------ handlers

/// `GET /api/v1/nav`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    s.v1.need("nav")?;
    ok(&document(&s.v1))
}

fn id_param(p: &Params) -> Result<String, ApiError> {
    let id = p.get("id");
    if !is_lower_hex(id, 32) {
        return Err(invalid_value("the pack id is 32 lowercase hex"));
    }
    Ok(id.to_owned())
}

/// Clears `writing` when the chunk ends, however it ends.
struct Writing(Arc<AppState>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.v1.nav.lock().writing = false;
    }
}

fn busy(what: &'static str) -> ApiError {
    ApiError::new(409, "busy", what).retry_after(2)
}

fn mismatch(received: u64) -> ApiError {
    ApiError::new(
        409,
        "upload_offset_mismatch",
        "offset does not match the bytes received",
    )
    .details(json!({ "received_bytes": received }))
}

/// Before a chunk: every refusal, and the temporary file opened at `offset`.
fn begin(
    s: &Arc<AppState>,
    id: &str,
    offset: u64,
    size: Option<u64>,
) -> Result<(Chunk, u64, Writing), ApiError> {
    let v1 = &s.v1;
    need_addon(v1)?;
    card(v1)?;
    standing(v1)?;
    let d = dir(v1);
    let part = d.join(PART);
    if offset == 0 {
        let total = size.ok_or_else(|| invalid_value("size is required with offset=0"))?;
        // A pack is never smaller than its header and its checksums.
        if total < 1024 {
            return Err(invalid_value("size out of range"));
        }
        let all = entries(v1);
        // What stays: every file but the one this pack replaces and an earlier attempt.
        let stays: u64 = all
            .iter()
            .filter(|e| e.path != part && e.pack.as_ref().is_none_or(|p| p.id != id))
            .map(|e| e.bytes)
            .sum();
        let max = cap(v1);
        if total > max || stays + total > max {
            return Err(
                ApiError::new(413, "maps_full", "no room for this map").details(json!({
                    "max_bytes": max, "used_bytes": stays, "size": total,
                })),
            );
        }
        let old = std::fs::metadata(&part).map_or(0, |m| m.len());
        let free = crate::sys::sd_free_bytes(v1.dev.sd_root()).map_or(0, |f| f.0);
        if free + old < total + CARD_MARGIN {
            return Err(
                ApiError::new(507, "no_space", "the card is full").details(json!({
                    "free_bytes": free + old, "size": total,
                })),
            );
        }
    }
    let total = {
        let mut g = v1.nav.lock();
        if g.writing {
            return Err(busy("another chunk is being written"));
        }
        if g.upload.as_ref().is_some_and(|u| u.state == "verifying") {
            return Err(busy("a map is being checked"));
        }
        let total = if offset == 0 {
            let total = size.unwrap_or(0);
            g.upload = Some(Upload {
                id: id.to_owned(),
                size: total,
                received: 0,
                state: "receiving",
                error: None,
            });
            total
        } else {
            match g
                .upload
                .as_ref()
                .filter(|u| u.id == id && u.state == "receiving")
            {
                Some(u) if u.received == offset => u.size,
                Some(u) => return Err(mismatch(u.received)),
                None => return Err(mismatch(0)),
            }
        };
        g.writing = true;
        total
    };
    let guard = Writing(s.clone());
    let f = v1.cfg.nav.store.begin(&d, offset).map_err(|e| {
        log(&format!("nav: map upload: {e}"));
        internal("map upload: the card cannot be written")
    })?;
    Ok((f, total, guard))
}

/// `PUT /api/v1/nav/packs/{id}?offset=N&size=TOTAL` (body ≤ 4 MiB): one chunk of a pack.
pub fn upload(s: Arc<AppState>, req: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        let v1 = &s.v1;
        v1.need("nav")?;
        let ctx = ctx_of(&req);
        let id = id_param(&params)?;
        let q = crate::httputil::Query::parse(req.uri().query().unwrap_or(""));
        let offset: u64 = q
            .get("offset")
            .parse()
            .map_err(|_| invalid_value("offset is required"))?;
        let size: Option<u64> = match q.get("size") {
            "" => None,
            v => Some(v.parse().map_err(|_| invalid_value("bad size"))?),
        };
        let (st, id2) = (s.clone(), id.clone());
        let (mut chunk, total, _writing) =
            tokio::task::spawn_blocking(move || begin(&st, &id2, offset, size))
                .await
                .map_err(|_| internal("internal error"))??;
        let mut hasher = Sha256::new();
        let mut body = req.into_body();
        let mut n: u64 = 0;
        let mut err: Option<ApiError> = None;
        loop {
            let data = match auth::next_data(&mut body, v1.body_wait()).await {
                Ok(Some(d)) => d,
                Ok(None) => break,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            };
            n += data.len() as u64;
            if n > MAX_CHUNK || offset + n > total {
                err = Some(ApiError::new(
                    413,
                    "too_large",
                    "chunk too large or past size",
                ));
                break;
            }
            hasher.update(&data);
            let r = tokio::task::spawn_blocking(move || {
                let res = chunk.write(&data);
                (chunk, res)
            })
            .await;
            match r {
                Ok((c, Ok(()))) => chunk = c,
                Ok((c, Err(e))) => {
                    let _ = tokio::task::spawn_blocking(move || c.abort(offset)).await;
                    return Err(internal(format!("map upload: {e}")));
                }
                Err(_) => return Err(internal("internal error")),
            }
        }
        let digest: [u8; 32] = hasher.finalize().into();
        if err.is_none() && n == 0 {
            err = Some(invalid_value("empty chunk"));
        }
        if err.is_none()
            && let Some(v) = &ctx.verified
            && let Err(e) = v.check_body(&digest)
        {
            err = Some(e.into());
        }
        if let Some(e) = err {
            // Not taken: the file is cut back to where the chunk began.
            let _ = tokio::task::spawn_blocking(move || chunk.abort(offset)).await;
            return Err(e);
        }
        // Onto the card now: at most one chunk is ever waiting in memory to be written.
        let synced = tokio::task::spawn_blocking(move || chunk.finish()).await;
        if !matches!(synced, Ok(Ok(()))) {
            let (st, d) = (s.clone(), dir(v1));
            let _ = tokio::task::spawn_blocking(move || st.v1.cfg.nav.store.cut(&d, offset)).await;
            return Err(internal("map upload: the card did not take the chunk"));
        }
        let received = offset + n;
        let done = received == total;
        {
            let mut g = v1.nav.lock();
            if let Some(u) = g.upload.as_mut().filter(|u| u.id == id) {
                u.received = received;
                if done {
                    u.state = "verifying";
                }
            }
        }
        if done {
            let st = s.clone();
            tokio::task::spawn_blocking(move || finish(&st.v1, &id));
        }
        ok(&json!({
            "received_bytes": received,
            "state": if done { "verifying" } else { "receiving" },
        }))
    })
}

/// Reads the finished upload back whole and gives it its name, or drops it.
fn finish(v1: &V1, id: &str) {
    let d = dir(v1);
    let checked = v1
        .cfg
        .nav
        .navd
        .connect()
        .and_then(|mut n| n.verify(id))
        .map_err(|e| log(&format!("nav: {e}")))
        .map_or(Err("unreadable"), |r| {
            r.map_err(|why| match why.as_str() {
                "bad_pack" => "bad_pack",
                "wrong_id" => "wrong_id",
                _ => "unreadable",
            })
        });
    let store = &v1.cfg.nav.store;
    let placed = checked.and_then(|bytes| {
        // The same pack under another name (copied onto the card by hand) goes.
        let dest = d.join(format!("{id}.{EXT}"));
        for e in entries(v1) {
            if e.path != dest && e.pack.is_some_and(|p| p.id == id) {
                let _ = store.remove(&d, &file_name(&e.path));
            }
        }
        store.commit(&d, id).map_err(|_| "unreadable")?;
        Ok(bytes)
    });
    let mut g = v1.nav.lock();
    match placed {
        Ok(bytes) => {
            g.upload = None;
            log(&format!("nav: a map was stored ({bytes} bytes)"));
        }
        Err(why) => {
            let _ = store.remove(&d, PART);
            if let Some(u) = g.upload.as_mut() {
                u.state = "failed";
                u.error = Some(why);
            }
            log(&format!("nav: a map was refused: {why}"));
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Writes the route whole, then gives it its name. In RAM, so nothing is synced. The screen
/// and the follower run as other users and read it: 0644 in a 0755 folder.
fn write_route(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let d = file.parent().unwrap_or(Path::new("."));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(d)?;
    let tmp = d.join(".route.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)?;
    f.write_all(bytes)?;
    drop(f);
    std::fs::rename(&tmp, file)
}

fn remove_route(v1: &V1) -> io::Result<()> {
    match std::fs::remove_file(&v1.cfg.nav.route_file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `DELETE /api/v1/nav/packs/{id}`: the pack, an upload of it, and a route on it.
pub fn remove(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("nav")?;
    let id = id_param(&req.params)?;
    card(v1)?;
    standing(v1)?;
    let mut found = false;
    {
        let mut g = v1.nav.lock();
        if g.writing {
            return Err(busy("a chunk is being written"));
        }
        if let Some(u) = g.upload.as_ref().filter(|u| u.id == id) {
            if u.state == "verifying" {
                return Err(busy("this map is being checked"));
            }
            g.upload = None;
            let _ = v1.cfg.nav.store.remove(&dir(v1), PART);
            found = true;
        }
    }
    for e in entries(v1) {
        if e.pack.is_some_and(|p| p.id == id) {
            v1.cfg
                .nav
                .store
                .remove(&dir(v1), &file_name(&e.path))
                .map_err(|e| internal(format!("map: {e}")))?;
            found = true;
        }
    }
    if !found {
        return Err(not_found("no such map"));
    }
    if route_summary(v1).is_some_and(|r| r["pack"] == id.as_str()) {
        remove_route(v1).map_err(|e| internal(format!("route: {e}")))?;
    }
    log("nav: a map was removed");
    ok(&document(v1))
}

fn bad_route(reason: &'static str) -> ApiError {
    ApiError::new(400, "bad_route", format!("route refused: {reason}"))
        .details(json!({ "reason": reason }))
}

/// Checks a route against the pack it names and stores it.
fn store_route(v1: &V1, bytes: &[u8]) -> Result<Value, ApiError> {
    let off = || ApiError::new(409, "guidance_off", "route guidance is switched off");
    need_addon(v1)?;
    if !guidance_on(v1) {
        return Err(off());
    }
    let (pack_id, _) = dtt_nav::session::decode(bytes).ok_or_else(|| bad_route("format"))?;
    let id = dtt_core::encoding::hex(&pack_id);
    let all = entries(v1);
    if find(&all, &id).is_none() {
        return Err(
            ApiError::new(409, "pack_missing", "the route's map is not on the camera")
                .details(json!({ "pack": id })),
        );
    }
    // Every edge exists, follows the one before and breaks no turn restriction. Nothing of
    // the reason is logged or sent back: it would say where the route goes.
    let fits = v1.cfg.nav.navd.connect().and_then(|mut n| n.check(bytes));
    match fits {
        Ok(Ok(())) => {}
        Ok(Err(why)) => {
            return Err(bad_route(if why == "map" { "map" } else { "impossible" }));
        }
        Err(e) => {
            log(&format!("nav: {e}"));
            return Err(
                ApiError::new(503, "navd_unavailable", "navigation does not answer").retry_after(5),
            );
        }
    }
    write_route(&v1.cfg.nav.route_file, bytes).map_err(|e| internal(format!("route: {e}")))?;
    // Switched off while the route was being checked.
    if !guidance_on(v1) {
        remove_route(v1).map_err(|e| internal(format!("route: {e}")))?;
        return Err(off());
    }
    log("nav: a route was stored");
    Ok(document(v1))
}

/// `PUT /api/v1/nav/route`, body the route (`dtt_nav::session::encode`). Allowed while
/// moving: nothing is written to the card.
pub fn route_put(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("nav")?;
        let ctx = ctx_of(&req);
        let mut body = req.into_body();
        let buf = auth::read_body(&mut body, MAX_ROUTE_BYTES, s.v1.body_wait()).await?;
        if let Some(v) = &ctx.verified {
            v.check_body(&dtt_core::encoding::sha256(&buf))
                .map_err(ApiError::from)?;
        }
        let st = s.clone();
        let doc = tokio::task::spawn_blocking(move || store_route(&st.v1, &buf))
            .await
            .map_err(|_| internal("internal error"))??;
        ok(&doc)
    })
}

/// `DELETE /api/v1/nav/route`: guidance ends.
pub fn route_delete(s: &AppState, _: &Req) -> HResult {
    s.v1.need("nav")?;
    remove_route(&s.v1).map_err(|e| internal(format!("route: {e}")))?;
    ok(&document(&s.v1))
}

/// `DELETE /api/v1/nav/addon`: guidance is switched off, then the updater removes navd. The
/// maps stay on the card. One that is not there is no error.
pub fn addon_delete(s: &AppState, _: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("nav")?;
    v1.need("update")?;
    set_guidance(v1, false).map_err(|e| internal(format!("route guidance: {e}")))?;
    super::update::remove_addon(v1, dtt_navd::NAME)?;
    log("nav: the add-on was removed");
    ok(&document(v1))
}

/// Factory reset: the route goes. The packs are files on the card, like the clips, and stay.
pub fn factory_reset(v1: &V1) {
    if let Err(e) = remove_route(v1) {
        log(&format!("factory reset: route: {e}"));
    }
}
