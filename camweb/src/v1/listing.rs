//! The clip listing (`GET /api/v1/files`, API.md §8.2): files grouped by clip, newest first,
//! with cursor pagination.
//!
//! It runs beside a recorder that writes to the same card, on a slow CPU, so a page costs:
//! - every recording folder read once, for the order and the total; only the names are kept;
//! - each sidecar folder of the page's clips (thumbnails, low-res, hashes, telemetry) read
//!   once. FAT32 has no index: asking for one name walks the folder, and for a name that is
//!   not there all of it, so a question per clip and sidecar walked each folder hundreds of
//!   times a page;
//! - one `stat` per file of the page;
//! - the first kilobyte of the manifest of each saved clip (its `reason`).
//!
//! No recording is opened. Clip lengths come from [`crate::lengths`], which reads the missing
//! ones after the answer has gone out.

use std::collections::HashMap;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dtt_core::encoding::{b64u, unb64u};
use dtt_core::media::{Camera, Category, ClipName, FolderKind, camera_folder};
use dtt_core::time::format_rfc3339;
use serde::Serialize;
use serde::de::{Deserializer as _, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;

use super::files::{growing, mtime_s, sd_ok};
use super::http::{ApiError, HResult, invalid_value, ok};
use crate::files::media_kind;
use crate::httputil::Query;
use crate::lengths::{Length, Lengths};
use crate::router::Req;
use crate::state::AppState;

/// The listing's access to the card, counted in tests.
mod card {
    use std::fs::{Metadata, ReadDir};
    use std::io;
    use std::path::Path;

    #[cfg(test)]
    thread_local! {
        /// (folders read, files asked for by name).
        pub static COUNT: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    }

    #[cfg(test)]
    fn count(folders: usize, names: usize) {
        COUNT.with(|c| c.set((c.get().0 + folders, c.get().1 + names)));
    }

    pub fn read_dir(p: &Path) -> io::Result<ReadDir> {
        #[cfg(test)]
        count(1, 0);
        std::fs::read_dir(p)
    }

    pub fn metadata(p: &Path) -> io::Result<Metadata> {
        #[cfg(test)]
        count(0, 1);
        std::fs::metadata(p)
    }

    pub fn exists(p: &Path) -> bool {
        #[cfg(test)]
        count(0, 1);
        p.exists()
    }
}

/// A recording on the card. Only valid clip names get here, so their parts are where the fixed
/// layout has them (`TTYYYYMMDD-HHMMSS-NNNNNNC.ext`) and compare as text.
struct Recording {
    category: Category,
    camera: Camera,
    name: String,
}

/// Start time and index in a clip name, and in the names of its sidecars.
const WHEN: std::ops::Range<usize> = 2..24;

impl Recording {
    fn when(&self) -> &str {
        &self.name[WHEN]
    }

    fn type_code(&self) -> &str {
        &self.name[..WHEN.start]
    }

    /// `ClipName::base`: the name without camera letter and extension.
    fn base(&self) -> &str {
        &self.name[..WHEN.end]
    }

    /// Newest first; clips of one name in two categories (a move into Event under way) in
    /// category order, as the files of one clip front first.
    fn order(&self, other: &Self) -> std::cmp::Ordering {
        other
            .when()
            .cmp(self.when())
            .then_with(|| other.type_code().cmp(self.type_code()))
            .then_with(|| self.category.folder().cmp(other.category.folder()))
    }

    fn same_clip(&self, other: &Self) -> bool {
        self.category == other.category && self.base() == other.base()
    }

    fn key(&self) -> Option<Key> {
        let c = ClipName::parse(&self.name).ok()?;
        Some((c.local_time.to_string(), c.index, c.base()))
    }
}

/// A clip's place in the order: local time, index, base name.
type Key = (String, u32, String);

fn encode_cursor(k: &Key) -> String {
    b64u(format!("{}|{}|{}", k.0, k.1, k.2).as_bytes())
}

fn decode_cursor(c: &str) -> Option<Key> {
    let s = String::from_utf8(unb64u(c)?).ok()?;
    let mut p = s.splitn(3, '|');
    Some((
        p.next()?.to_owned(),
        p.next()?.parse().ok()?,
        p.next()?.to_owned(),
    ))
}

/// Every recording of the folders, in listing order.
fn gather(sd: &Path, cats: &[Category], cams: &[Camera]) -> Vec<Recording> {
    let mut all = Vec::new();
    for &category in cats {
        for &camera in cams {
            let Ok(rd) = card::read_dir(&sd.join(category.folder()).join(camera.folder())) else {
                continue;
            };
            for e in rd.filter_map(Result::ok) {
                let Ok(name) = e.file_name().into_string() else {
                    continue;
                };
                // The type comes with the folder entry, no question to the card.
                if ClipName::parse(&name).is_ok_and(|c| c.camera == camera)
                    && e.file_type().is_ok_and(|t| t.is_file())
                {
                    all.push(Recording {
                        category,
                        camera,
                        name,
                    });
                }
            }
        }
    }
    all.sort_by(Recording::order); // stable: front before rear, as read
    all
}

/// A folder of sidecars.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Folder {
    Camera(FolderKind, Camera),
    Telemetry,
}

/// The sidecars of a page's clips: each folder is read when it is first asked for.
struct Sidecars<'a> {
    sd: &'a Path,
    /// Oldest and newest [`WHEN`] of the page: only names between them are kept.
    span: (&'a str, &'a str),
    folders: Vec<((Category, Folder), Option<Names>)>,
}

/// Names in a folder as they are on the card, by their lower-case form.
type Names = HashMap<String, String>;

impl<'a> Sidecars<'a> {
    fn new(sd: &'a Path, page: &[&'a [Recording]]) -> Sidecars<'a> {
        let when = |clip: Option<&&'a [Recording]>| {
            clip.and_then(|c| c.first())
                .map_or("", |r: &'a Recording| r.when())
        };
        Sidecars {
            sd,
            span: (when(page.last()), when(page.first())),
            folders: Vec::new(),
        }
    }

    /// The page's names in a folder: none if there is no such folder, `None` if the card does
    /// not say.
    fn names(&self, cat: Category, folder: Folder) -> Option<Names> {
        let dir = match folder {
            Folder::Camera(kind, cam) => camera_folder(kind, cam),
            Folder::Telemetry => dtt_core::telemetry::DIR.to_owned(),
        };
        let rd = match card::read_dir(&self.sd.join(cat.folder()).join(dir)) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Names::new()),
            Err(_) => return None,
        };
        let mut names = Names::new();
        for e in rd {
            let Ok(n) = e.ok()?.file_name().into_string() else {
                continue;
            };
            if n.get(WHEN)
                .is_some_and(|w| (self.span.0..=self.span.1).contains(&w))
            {
                names.insert(n.to_ascii_lowercase(), n);
            }
        }
        Some(names)
    }

    /// Whether the sidecar `rel` (a path from the card's root) in `folder` exists.
    fn has(&mut self, cat: Category, folder: Folder, rel: &str) -> bool {
        let key = (cat, folder);
        let at = match self.folders.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                let names = self.names(cat, folder);
                self.folders.push((key, names));
                self.folders.len() - 1
            }
        };
        let name = rel.rsplit('/').next().unwrap_or(rel);
        match &self.folders[at].1 {
            Some(names) => match names.get(&name.to_ascii_lowercase()) {
                None => false,
                Some(n) if n == name => true,
                // Another case: the same file on the card's FAT, not on every file system.
                Some(_) => card::exists(&self.sd.join(rel)),
            },
            None => card::exists(&self.sd.join(rel)),
        }
    }
}

#[derive(Serialize)]
struct FileJson<'a> {
    camera: &'static str,
    name: &'a str,
    path: String,
    size_bytes: u64,
    modified_at: String,
    kind: &'static str,
    growing: bool,
    thumb: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    low_res_path: Option<String>,
}

#[derive(Serialize)]
struct ClipJson<'a> {
    id: String,
    category: &'static str,
    #[serde(rename = "type")]
    type_code: &'a str,
    local_time: String,
    index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_s: Option<f64>,
    protected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    hashed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    telemetry: Option<bool>,
    files: Vec<FileJson<'a>>,
}

#[derive(Serialize)]
struct PageJson<'a> {
    items: Vec<ClipJson<'a>>,
    next_cursor: Option<String>,
    total: usize,
}

/// First read of a manifest or its journal: the `reason` is among the first fields, ahead of a
/// record per fragment (some 15 KB for a one-minute clip).
const MANIFEST_HEAD: u64 = 1024;

/// The top-level `reason` of the JSON object that `json` starts with; `Err` when it ends before
/// that is known.
fn reason_in(json: &[u8]) -> Result<Option<Value>, serde_json::Error> {
    struct Find<'a>(&'a mut Option<Value>);
    impl<'de> Visitor<'de> for Find<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<(), A::Error> {
            while let Some(k) = m.next_key::<String>()? {
                if k == "reason" {
                    *self.0 = Some(m.next_value()?);
                    return Ok(()); // the rest is not looked at
                }
                m.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }
    let mut found = None;
    let r = serde_json::Deserializer::from_slice(json).deserialize_map(Find(&mut found));
    match found {
        Some(v) => Ok(Some(v)),
        None => r.map(|()| None),
    }
}

/// [`reason_in`] a file; `None` too when it cannot be read.
fn reason_of(path: &Path) -> Option<Value> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut text = Vec::new();
    f.by_ref().take(MANIFEST_HEAD).read_to_end(&mut text).ok()?;
    if let Ok(r) = reason_in(&text) {
        return r;
    }
    f.read_to_end(&mut text).ok()?;
    reason_in(&text).ok()?
}

/// The `reason` of a protected clip file (`gsensor`, `parking`, `manual`, `marked`) from its
/// Incident manifest, or from the header line of the manifest journal (`.manifest.partial`)
/// while the clip is still written. Marked moments are `EV` files on the card, as the stock
/// recorder's own locked clips, so the reason is what tells them apart (API.md §9.1).
fn saved_reason(side: &mut Sidecars, cat: Category, name: &str) -> Option<String> {
    let c = ClipName::parse(name).ok()?;
    let hashes = Folder::Camera(FolderKind::Hashes, c.camera);
    let manifest = c.manifest_paths(cat).0;
    let journal = format!("{}partial", manifest.strip_suffix("json")?);
    let sd = side.sd;
    let read = |rel: &str| reason_of(&sd.join(rel));
    let (signed, open) = (
        side.has(cat, hashes, &manifest),
        side.has(cat, hashes, &journal),
    );
    let reason = match (signed, open) {
        (true, _) => read(&manifest),
        // The manifest replaces the journal when the clip closes, which can be just now.
        (false, true) => read(&journal).or_else(|| read(&manifest)),
        (false, false) => None,
    };
    reason?
        .as_str()
        .filter(|r| matches!(*r, "gsensor" | "parking" | "manual" | "marked"))
        .map(str::to_owned)
}

/// What a listing depends on besides the card.
struct Context<'a> {
    sd: &'a Path,
    /// [`crate::v1::V1::open_file_age`].
    open_file_age: Duration,
    /// Feature `moments`: `EV` clips say why they were saved.
    moments: bool,
    /// Feature `telemetry`.
    telemetry: bool,
    /// System clock to UTC, seconds.
    to_utc: &'a dyn Fn(i64) -> i64,
    lengths: &'a Lengths,
}

/// One clip; a recording whose length is not known yet is added to `unread`.
fn clip_json<'a>(
    cx: &Context,
    side: &mut Sidecars,
    clip: &'a [Recording],
    unread: &mut Vec<PathBuf>,
) -> Option<ClipJson<'a>> {
    let first = clip.first()?;
    let cat = first.category;
    let name = ClipName::parse(&first.name).ok()?;
    let mut files = Vec::with_capacity(clip.len());
    let mut hashed = false;
    let mut duration = None;
    // The first recording that has a length gives the clip's; one not read yet is waited for,
    // so that a clip does not change its length when it is.
    let mut ask = true;
    for r in clip {
        let path = format!("{}/{}/{}", cat.folder(), r.camera.folder(), r.name);
        let full = cx.sd.join(&path);
        let Ok(md) = card::metadata(&full) else {
            continue; // deleted since the folder was read
        };
        let Ok(cn) = ClipName::parse(&r.name) else {
            continue;
        };
        let kind = media_kind(&r.name);
        if ask && kind == "video" {
            match cx.lengths.known(&full, &md) {
                Length::Known(d) => (duration, ask) = (Some(d), false),
                Length::Missing => {}
                Length::Growing => ask = false,
                Length::Unread => {
                    unread.push(full);
                    ask = false;
                }
            }
        }
        let folder = |kind| Folder::Camera(kind, r.camera);
        hashed |= side.has(cat, folder(FolderKind::Hashes), &cn.manifest_paths(cat).0);
        let low = cn.path(cat, FolderKind::LowRes);
        files.push(FileJson {
            camera: r.camera.api_name(),
            name: &r.name,
            size_bytes: md.len(),
            modified_at: format_rfc3339((cx.to_utc)(mtime_s(&md))),
            kind: if kind.is_empty() { "video" } else { kind },
            growing: growing(&md, cx.open_file_age),
            thumb: side.has(cat, folder(FolderKind::Thumbnail), &cn.thumbnail_path(cat)),
            low_res_path: side
                .has(cat, folder(FolderKind::LowRes), &low)
                .then_some(low),
            path,
        });
    }
    let reason = match first.type_code() {
        // Written by an earlier recorderd; marked moments are `EV` now (CAMERA-ISSUES R16).
        "MK" => Some("marked".to_owned()),
        // Why an EV clip was saved is in its manifest (or, while it is written, the journal),
        // which only recorderd (and the mock) write; the stock recorder does not say.
        "EV" if cx.moments => Some(
            clip.iter()
                .find_map(|r| saved_reason(side, cat, &r.name))
                .unwrap_or_else(|| "gsensor".to_owned()),
        ),
        _ => None,
    };
    let telemetry = cx.telemetry.then(|| {
        let rel = dtt_core::telemetry::sidecar_path(cat, first.base());
        side.has(cat, Folder::Telemetry, &rel)
    });
    Some(ClipJson {
        id: format!("{}/{}", cat.folder(), first.base()),
        category: cat.folder(),
        type_code: first.type_code(),
        local_time: name.local_time.to_string(),
        index: name.index,
        duration_s: duration.map(|d| (d * 1000.0).round() / 1000.0),
        protected: cat == Category::Event || hashed,
        reason,
        hashed,
        telemetry,
        files,
    })
}

/// The page of at most `limit` clips after `after`, and its recordings whose length has to be
/// read.
fn page<'a>(
    cx: &Context,
    all: &'a [Recording],
    after: Option<&Key>,
    limit: usize,
) -> (PageJson<'a>, Vec<PathBuf>) {
    let clips: Vec<&[Recording]> = all.chunk_by(Recording::same_clip).collect();
    // Newest first, so what is not older than the cursor is at the front. The cursor's own clip
    // may be gone.
    let from = after.map_or(0, |a| {
        clips.partition_point(|c| c.first().and_then(Recording::key).is_some_and(|k| k >= *a))
    });
    let rest = &clips[from..];
    let page = &rest[..rest.len().min(limit)];
    let mut side = Sidecars::new(cx.sd, page);
    let mut unread = Vec::new();
    let items = page
        .iter()
        .filter_map(|c| clip_json(cx, &mut side, c, &mut unread))
        .collect();
    let next_cursor = (rest.len() > page.len())
        .then(|| page.last()?.first()?.key())
        .flatten()
        .map(|k| encode_cursor(&k));
    let page = PageJson {
        items,
        next_cursor,
        total: clips.len(),
    };
    (page, unread)
}

fn parse_limit(q: &Query) -> Result<usize, ApiError> {
    match q.get("limit") {
        "" => Ok(50),
        l => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| invalid_value("limit must be 1-200")),
    }
}

/// `GET /api/v1/files?category=&camera=all|front|rear&limit=&cursor=`.
pub fn list(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("files")?;
    sd_ok(v1)?;
    let q = &req.query;
    let cats: Vec<Category> = match q.get("category") {
        "" => Category::ALL.to_vec(),
        c => vec![Category::from_folder(c).ok_or_else(|| invalid_value("unknown category"))?],
    };
    let cams: Vec<Camera> = match q.get("camera") {
        "" | "all" => vec![Camera::Front, Camera::Rear],
        c => vec![Camera::from_api_name(c).ok_or_else(|| invalid_value("unknown camera"))?],
    };
    let limit = parse_limit(q)?;
    let after = match q.get("cursor") {
        "" => None,
        c => Some(decode_cursor(c).ok_or_else(|| invalid_value("bad cursor"))?),
    };
    let sd = v1.dev.sd_root();
    let all = gather(sd, &cats, &cams);
    let cx = Context {
        sd,
        open_file_age: v1.open_file_age(),
        moments: v1.has("moments"),
        telemetry: v1.has("telemetry"),
        to_utc: &|t| v1.sys_to_utc(t),
        lengths: &v1.lengths,
    };
    let (page, unread) = page(&cx, &all, after.as_ref(), limit);
    let r = ok(&page);
    v1.lengths.want(unread);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lengths::tests::{mp4, set_age};
    use crate::v1::files::IN_USE_WINDOW;
    use serde_json::json;
    use std::sync::Arc;

    /// The listing before it was rewritten for the card's sake, as the reference: a question to
    /// the card per clip and sidecar, every manifest read whole.
    mod before {
        use super::super::{Key, card, encode_cursor};
        use crate::files::{media_kind, mp4_duration};
        use crate::v1::files::{IN_USE_WINDOW, growing, mtime_s};
        use dtt_core::media::{Camera, Category, ClipName, FolderKind};
        use dtt_core::time::format_rfc3339;
        use serde_json::{Value, json};
        use std::collections::BTreeMap;
        use std::path::Path;

        pub struct Clip {
            category: Category,
            name: ClipName,
            files: Vec<(Camera, String)>,
        }

        impl Clip {
            fn key(&self) -> Key {
                (
                    self.name.local_time.to_string(),
                    self.name.index,
                    self.name.base(),
                )
            }
        }

        fn read_names(dir: &Path) -> Vec<String> {
            card::read_dir(dir)
                .map(|rd| {
                    rd.filter_map(Result::ok)
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|n| !n.starts_with('.'))
                        .collect()
                })
                .unwrap_or_default()
        }

        fn gather(sd: &Path, cats: &[Category], cams: &[Camera]) -> Vec<Clip> {
            let mut by_id: BTreeMap<(String, String), Clip> = BTreeMap::new();
            for &cat in cats {
                for &cam in cams {
                    for n in read_names(&sd.join(cat.folder()).join(cam.folder())) {
                        let Ok(c) = ClipName::parse(&n) else { continue };
                        if c.camera != cam {
                            continue;
                        }
                        by_id
                            .entry((cat.folder().to_owned(), c.base()))
                            .or_insert_with(|| Clip {
                                category: cat,
                                name: c.clone(),
                                files: Vec::new(),
                            })
                            .files
                            .push((cam, n));
                    }
                }
            }
            let mut v: Vec<Clip> = by_id.into_values().collect();
            for c in &mut v {
                c.files.sort_by_key(|(cam, _)| *cam == Camera::Rear);
            }
            v.sort_by_key(|c| std::cmp::Reverse(c.key()));
            v
        }

        fn saved_reason(sd: &Path, cat: Category, name: &str) -> Option<String> {
            let manifest = sd.join(ClipName::parse(name).ok()?.manifest_paths(cat).0);
            let text = std::fs::read_to_string(&manifest).ok().or_else(|| {
                let journal = std::fs::read_to_string(manifest.with_extension("partial")).ok()?;
                journal.lines().next().map(str::to_owned)
            })?;
            let v: Value = serde_json::from_str(&text).ok()?;
            v.get("reason")?
                .as_str()
                .filter(|r| matches!(*r, "gsensor" | "parking" | "manual" | "marked"))
                .map(str::to_owned)
        }

        fn clip_json(sd: &Path, c: &Clip, features: bool) -> Value {
            let mut files = Vec::new();
            let mut hashed = false;
            let mut duration = None;
            for (cam, n) in &c.files {
                let path = format!("{}/{}/{}", c.category.folder(), cam.folder(), n);
                let Ok(md) = card::metadata(&sd.join(&path)) else {
                    continue;
                };
                let Ok(cn) = ClipName::parse(n) else { continue };
                let low = cn.path(c.category, FolderKind::LowRes);
                let kind = media_kind(n);
                if duration.is_none() && kind == "video" {
                    duration = mp4_duration(&sd.join(&path)).ok();
                }
                hashed |= card::exists(&sd.join(cn.manifest_paths(c.category).0));
                let mut f = json!({
                    "camera": cam.api_name(), "name": n, "size_bytes": md.len(),
                    "modified_at": format_rfc3339(mtime_s(&md)),
                    "kind": if kind.is_empty() { "video" } else { kind },
                    "growing": growing(&md, IN_USE_WINDOW),
                    "thumb": card::exists(&sd.join(cn.thumbnail_path(c.category))),
                });
                if card::exists(&sd.join(&low)) {
                    f["low_res_path"] = json!(low);
                }
                f["path"] = json!(path);
                files.push(f);
            }
            let tc = c.name.type_code.as_str();
            let reason = match tc {
                "MK" => Some("marked".to_owned()),
                "EV" if features => Some(
                    c.files
                        .iter()
                        .find_map(|(_, n)| saved_reason(sd, c.category, n))
                        .unwrap_or_else(|| "gsensor".to_owned()),
                ),
                _ => None,
            };
            let mut o = json!({
                "id": format!("{}/{}", c.category.folder(), c.name.base()),
                "category": c.category.folder(), "type": tc,
                "local_time": c.name.local_time.to_string(), "index": c.name.index,
                "protected": c.category == Category::Event || hashed, "hashed": hashed,
                "files": files,
            });
            if let Some(d) = duration {
                o["duration_s"] = json!((d * 1000.0).round() / 1000.0);
            }
            if features {
                let rel = dtt_core::telemetry::sidecar_path(c.category, &c.name.base());
                o["telemetry"] = json!(card::exists(&sd.join(rel)));
            }
            if let Some(r) = reason {
                o["reason"] = json!(r);
            }
            o
        }

        pub fn list(
            sd: &Path,
            cats: &[Category],
            cams: &[Camera],
            after: Option<&Key>,
            limit: usize,
            features: bool,
        ) -> Value {
            let all = gather(sd, cats, cams);
            let page: Vec<&Clip> = all
                .iter()
                .filter(|c| after.is_none_or(|a| c.key() < *a))
                .take(limit + 1)
                .collect();
            let more = page.len() > limit;
            let page = &page[..page.len().min(limit)];
            let items: Vec<Value> = page.iter().map(|c| clip_json(sd, c, features)).collect();
            let next = if more {
                page.last().map(|c| encode_cursor(&c.key()))
            } else {
                None
            };
            json!({"items": items, "next_cursor": next, "total": all.len()})
        }
    }

    const BOTH: [Camera; 2] = [Camera::Front, Camera::Rear];
    const OLD: Duration = Duration::from_secs(3600);

    struct Card(PathBuf);

    impl Card {
        fn new(name: &str) -> Card {
            let d =
                std::env::temp_dir().join(format!("camweb-listing-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Card(d)
        }

        fn put(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
            p
        }

        /// A closed recording with a length.
        fn clip(&self, rel: &str, secs: u32) -> PathBuf {
            let p = self.put(rel, &mp4(secs));
            set_age(&p, OLD);
            p
        }

        fn list(
            &self,
            lengths: &Lengths,
            (cats, cams): (&[Category], &[Camera]),
            after: Option<&Key>,
            limit: usize,
            features: bool,
        ) -> (Value, Vec<PathBuf>) {
            let all = gather(&self.0, cats, cams);
            let cx = Context {
                sd: &self.0,
                open_file_age: IN_USE_WINDOW,
                moments: features,
                telemetry: features,
                to_utc: &|t| t,
                lengths,
            };
            let (p, unread) = page(&cx, &all, after, limit);
            (serde_json::to_value(&p).unwrap(), unread)
        }
    }

    impl Drop for Card {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn next_key(page: &Value) -> Option<Key> {
        page["next_cursor"].as_str().and_then(decode_cursor)
    }

    fn ids(page: &Value) -> Vec<String> {
        let items = page["items"].as_array().unwrap().iter();
        items
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Deterministic noise.
    struct Noise(u32);

    impl Noise {
        fn one_in(&mut self, n: u32) -> bool {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 16).is_multiple_of(n)
        }
    }

    fn manifest(reason: &str) -> Vec<u8> {
        // The fields before the reason, and enough behind it to go past the first read.
        let fragments: Vec<Value> = (0..60)
            .map(|i| json!({"i": i, "sha256": "0".repeat(64)}))
            .collect();
        format!(
            "{{\n \"format\": \"dtt-incident-manifest-v1\",\n \"clip_id\": \"x\",\n \
             \"reason\": \"{reason}\",\n \"fragments\": {}\n}}\n",
            json!(fragments)
        )
        .into_bytes()
    }

    /// Every category and camera with sidecars there, missing, and in another case; clips of
    /// one camera; a photo beside its video; one name in two categories; and files that are no
    /// clips.
    fn mixed_card(name: &str) -> Card {
        let card = Card::new(name);
        let mut r = Noise(7);
        let kinds = [
            ("Normal", "NO"),
            ("Event", "EV"),
            ("Event", "MK"),
            ("Parking", "PA"),
            ("Normal", "XX"),
            ("Photo", "PH"),
            ("Normal", "EV"),
        ];
        for i in 0..120u32 {
            let (cat, code) = kinds[(i % 7) as usize];
            // Several clips a minute: some share the time, and the index decides.
            let base = format!("{code}20261217-10{:02}00-{i:06}", i / 5);
            let ext = match code {
                "PH" => "jpg",
                _ if r.one_in(9) => "MP4",
                _ => "mp4",
            };
            let mut cams = vec![('F', "Front"), ('B', "Back")];
            if r.one_in(4) {
                cams.remove(usize::from(r.one_in(2)));
            }
            let writing = i > 115;
            for (letter, cam) in cams {
                let file = format!("{base}{letter}.{ext}");
                let rel = format!("{cat}/{cam}/{file}");
                if writing {
                    card.put(&rel, b"not closed yet");
                } else if r.one_in(10) {
                    set_age(&card.put(&rel, b"damaged"), OLD);
                } else {
                    card.clip(&rel, 10 + i);
                }
                if r.one_in(15) {
                    card.put(&format!("{cat}/{cam}/{base}{letter}.jpg"), b"photo");
                }
                if !r.one_in(3) {
                    card.put(&format!("{cat}/.t_{cam}/{base}{letter}.jpg"), b"t");
                } else if r.one_in(2) {
                    card.put(&format!("{cat}/.t_{cam}/{base}{letter}.JPG"), b"t");
                }
                if !r.one_in(3) {
                    card.put(&format!("{cat}/.s_{cam}/{file}"), b"s");
                } else if r.one_in(2) {
                    card.put(&format!("{cat}/.s_{cam}/{}", file.to_lowercase()), b"s");
                }
                let hashes = format!("{cat}/.h_{cam}/{file}.manifest");
                if r.one_in(3) {
                    let reasons = ["marked", "parking", "manual", "gsensor", "other"];
                    let reason = reasons[(i % 5) as usize];
                    card.put(&format!("{hashes}.json"), &manifest(reason));
                } else if r.one_in(3) {
                    card.put(
                        &format!("{hashes}.partial"),
                        b"{\"v\":1,\"reason\":\"marked\"}\n{\"i\":0}\n",
                    );
                }
            }
            if r.one_in(2) {
                card.put(&format!("{cat}/.tlm/{base}.jsonl"), b"{}");
            }
            if r.one_in(12) {
                // Half-way through a move into another category.
                card.clip(&format!("Parking/Front/{base}F.mp4"), 5);
            }
        }
        for junk in [
            "Normal/Front/NO20261332-101500-000001F.mp4",
            "Normal/Front/NO20261217-101500-000101B.mp4",
            "Normal/Front/.NO20261217-101500-000101F.mp4.tmp",
            "Normal/Front/notes.txt",
            "Normal/Back/no20261217-101500-000101B.mp4",
            "Normal/.t_Front/x",
            "GPSData000001.txt",
        ] {
            card.put(junk, b"junk");
        }
        std::fs::create_dir_all(card.0.join("Normal/Front/NO20261217-101500-000900F.mp4")).unwrap();
        card
    }

    #[test]
    fn the_listing_says_what_it_said_before() {
        let card = mixed_card("same");
        let lengths = Lengths::default();
        for r in gather(&card.0, &Category::ALL, &BOTH) {
            let rel = format!("{}/{}/{}", r.category.folder(), r.camera.folder(), r.name);
            lengths.read(&card.0.join(rel));
        }
        let one = |c: Category| vec![c];
        let mut pages = 0;
        for cats in [
            Category::ALL.to_vec(),
            one(Category::Normal),
            one(Category::Event),
            one(Category::Parking),
            one(Category::Lapse),
        ] {
            for cams in [&BOTH[..], &BOTH[..1], &BOTH[1..]] {
                for (limit, features) in [(1, true), (7, false), (50, true), (200, true)] {
                    let mut after: Option<Key> = None;
                    loop {
                        let want =
                            before::list(&card.0, &cats, cams, after.as_ref(), limit, features);
                        let (got, _) =
                            card.list(&lengths, (&cats, cams), after.as_ref(), limit, features);
                        assert_eq!(got, want, "{cats:?} {cams:?} {limit} after {after:?}");
                        pages += 1;
                        after = next_key(&got);
                        if after.is_none() {
                            break;
                        }
                    }
                }
            }
        }
        assert!(pages > 300, "{pages} pages");
        // A cursor nobody gave out goes to the same place as before.
        for k in ["", "2026", "2026-12-17T10:07:00", "zzz"] {
            let after = Some((k.to_owned(), 38, "NO".to_owned()));
            let want = before::list(&card.0, &Category::ALL, &BOTH, after.as_ref(), 9, true);
            let all = (&Category::ALL[..], &BOTH[..]);
            let (got, _) = card.list(&lengths, all, after.as_ref(), 9, true);
            assert_eq!(got, want, "after {k:?}");
        }
    }

    #[test]
    fn a_page_asks_the_card_little() {
        let card = Card::new("cost");
        for i in 0..250u32 {
            for (letter, cam) in [('F', "Front"), ('B', "Back")] {
                let base = format!("NO20261217-10{:02}{:02}-{i:06}{letter}", i / 60, i % 60);
                card.clip(&format!("Normal/{cam}/{base}.mp4"), 60);
                card.put(&format!("Normal/.t_{cam}/{base}.jpg"), b"t");
            }
        }
        let lengths = Lengths::default();
        let count = |f: &dyn Fn()| {
            card::COUNT.with(|c| c.set((0, 0)));
            f();
            card::COUNT.with(std::cell::Cell::get)
        };
        let new = count(&|| {
            card.list(&lengths, (&[Category::Normal], &BOTH), None, 200, true);
        });
        // Two recording folders, two each of thumbnails, low-res and hashes, and the
        // telemetry; one stat per file.
        assert_eq!(new, (9, 400));
        let old = count(&|| {
            before::list(&card.0, &[Category::Normal], &BOTH, None, 200, true);
        });
        assert_eq!(old, (2, 1800));
    }

    #[test]
    fn unknown_lengths_are_left_out_and_come_with_a_later_listing() {
        let card = Card::new("lengths");
        let a = card.clip("Normal/Front/NO20261217-101500-000001F.mp4", 60);
        card.clip("Normal/Back/NO20261217-101500-000001B.mp4", 59);
        let b = card.clip("Normal/Back/NO20261217-101600-000002B.mp4", 30);
        // Still being written.
        card.put("Normal/Front/NO20261217-101700-000003F.mp4", &mp4(12));
        card.put("Photo/Front/PH20261217-101800-000004F.jpg", b"photo");
        let lengths = Arc::new(Lengths::default());
        let all = (&Category::ALL[..], &BOTH[..]);
        let (first, unread) = card.list(&lengths, all, None, 50, true);
        let of = |page: &Value| -> Vec<Value> {
            let items = page["items"].as_array().unwrap().iter();
            items.map(|i| i["duration_s"].clone()).collect()
        };
        assert_eq!(
            of(&first),
            [Value::Null, Value::Null, Value::Null, Value::Null]
        );
        assert_eq!(lengths.reads(), 0, "no recording was read for the answer");
        // One recording a clip, the front one if there is one; not the one being written.
        assert_eq!(unread, [b, a]);
        lengths.want(unread);
        lengths.wait_idle();
        let (later, unread) = card.list(&lengths, all, None, 50, true);
        assert_eq!(
            of(&later),
            [Value::Null, Value::Null, json!(30.0), json!(60.0)]
        );
        assert!(unread.is_empty());
        // Nothing else changed.
        let strip = |mut v: Value| {
            for i in v["items"].as_array_mut().unwrap() {
                i.as_object_mut().unwrap().remove("duration_s");
            }
            v
        };
        assert_eq!(strip(later), strip(first));
    }

    #[test]
    fn pages_go_on_while_clips_come_and_go() {
        let card = Card::new("paging");
        let name = |i: u32| format!("Normal/Front/NO20261217-10{i:02}00-{i:06}F.mp4");
        for i in 0..10 {
            card.clip(&name(i), 60);
        }
        let lengths = Lengths::default();
        let normal = (&[Category::Normal][..], &BOTH[..]);
        let (p1, _) = card.list(&lengths, normal, None, 4, false);
        // The cursor's clip and one of the next page are deleted, and a new one is recorded.
        for i in [6, 4] {
            std::fs::remove_file(card.0.join(name(i))).unwrap();
        }
        card.clip(&name(10), 60);
        let (p2, _) = card.list(&lengths, normal, next_key(&p1).as_ref(), 4, false);
        let id = |i: u32| format!("Normal/NO20261217-10{i:02}00-{i:06}");
        assert_eq!(ids(&p1), [9, 8, 7, 6].map(id));
        assert_eq!(ids(&p2), [5, 3, 2, 1].map(id));
        assert_eq!(p2["total"], 9);
        let (p3, _) = card.list(&lengths, normal, next_key(&p2).as_ref(), 4, false);
        assert_eq!((ids(&p3), &p3["next_cursor"]), (vec![id(0)], &Value::Null));
    }

    /// Marked moments are `EV` files; the reason comes from the manifest, or from the journal
    /// header while the clip is written (CAMERA-ISSUES R16).
    #[test]
    fn saved_reason_from_the_manifest_or_the_journal() {
        let card = Card::new("reason");
        let name = "EV20261220-090000-000007F.mp4";
        let rec = [Recording {
            category: Category::Event,
            camera: Camera::Front,
            name: name.into(),
        }];
        let reason = || {
            let page = [&rec[..]];
            saved_reason(&mut Sidecars::new(&card.0, &page), Category::Event, name)
        };
        // Nothing yet.
        assert_eq!(reason(), None);
        // Being written: the journal's header line (fragment lines follow).
        card.put(
            &format!("Event/.h_Front/{name}.manifest.partial"),
            b"{\"v\":1,\"clip_id\":\"Event/EV20261220-090000-000007\",\"reason\":\"marked\"}\n\
              {\"i\":0,\"sha256\":\"00\"}\n",
        );
        assert_eq!(reason().as_deref(), Some("marked"));
        // Signed: the manifest wins.
        let signed = format!("Event/.h_Front/{name}.manifest.json");
        card.put(&signed, b"{\n \"reason\": \"parking\"\n}\n");
        assert_eq!(reason().as_deref(), Some("parking"));
        // An unknown reason is not reported.
        card.put(&signed, b"{\"reason\":\"x\"}");
        assert_eq!(reason(), None);
        // Past the first read: the whole file is looked at.
        let far = json!({"a": "x".repeat(3000), "reason": "manual"});
        card.put(&signed, far.to_string().as_bytes());
        assert_eq!(reason().as_deref(), Some("manual"));
    }
}
