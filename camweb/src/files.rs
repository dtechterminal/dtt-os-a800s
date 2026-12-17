//! Recordings on the SD card: listing, the path allowlist for downloads,
//! deletion rules and the MP4 duration reader.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::for_core::clip_name::name_time;
use crate::gps::valid_gps_name;
use crate::httputil::{path_clean, path_ext};
use crate::sys::{mtime_secs, path_err};

/// Recording folders on the SD card (from libDCF / Config.cgi).
pub const CATEGORIES: [&str; 5] = ["Normal", "Event", "Parking", "Lapse", "Photo"];

pub fn valid_category(c: &str) -> bool {
    CATEGORIES.contains(&c)
}

/// API camera name to folder.
pub fn camera_dir(cam: &str) -> Option<&'static str> {
    match cam {
        "front" => Some("Front"),
        "rear" => Some("Back"),
        _ => None,
    }
}

#[derive(Serialize, Debug)]
pub struct MediaFile {
    pub name: String,
    /// Relative to the SD root, forward slashes.
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sub: String,
    pub size: u64,
    /// Unix seconds.
    pub modified: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub time: String,
    /// "video" | "photo".
    pub kind: &'static str,
    #[serde(skip_serializing_if = "is_zero")]
    pub duration: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

pub fn media_kind(name: &str) -> &'static str {
    match path_ext(name).to_lowercase().as_str() {
        ".mp4" | ".ts" | ".mov" => "video",
        ".jpg" | ".jpeg" => "photo",
        _ => "",
    }
}

fn unix_secs(t: io::Result<SystemTime>) -> i64 {
    t.ok().and_then(mtime_secs).unwrap_or(0)
}

/// Lists one category/camera folder, newest first.
pub fn list_media(
    sd: &Path,
    category: &str,
    cam: &str,
    offset: usize,
    limit: usize,
) -> Result<(Vec<MediaFile>, usize), String> {
    if !valid_category(category) {
        return Err("unknown category".into());
    }
    let Some(cam_dir) = camera_dir(cam) else {
        return Err("unknown camera".into());
    };
    let dir = sd.join(category).join(cam_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(path_err("open", &dir, &e)),
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| !e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && !media_kind(n).is_empty())
        .collect();
    names.sort_by(|a, b| {
        let (ta, tb) = (name_time(a), name_time(b));
        tb.cmp(&ta).then_with(|| b.cmp(a))
    });
    let total = names.len();
    let offset = offset.min(total);
    let end = if limit > 0 && offset + limit < total {
        offset + limit
    } else {
        total
    };
    let mut out = Vec::with_capacity(end - offset);
    for n in &names[offset..end] {
        let full = dir.join(n);
        let Ok(md) = std::fs::metadata(&full) else {
            continue;
        };
        let mut mf = MediaFile {
            name: n.clone(),
            path: format!("{category}/{cam_dir}/{n}"),
            sub: String::new(),
            size: md.len(),
            modified: unix_secs(md.modified()),
            time: name_time(n),
            kind: media_kind(n),
            duration: 0.0,
        };
        // Low-resolution companion stream written by the camera for previews.
        if sd
            .join(category)
            .join(format!(".s_{cam_dir}"))
            .join(n)
            .exists()
        {
            mf.sub = format!("{category}/.s_{cam_dir}/{n}");
        }
        if mf.kind == "video"
            && let Ok(d) = mp4_duration(&full)
        {
            mf.duration = d;
        }
        out.push(mf);
    }
    Ok((out, total))
}

/// Maps an API path to a file inside an allowed SD folder. Only recording
/// folders (and their `.s_` preview folders) and GPS logs are reachable;
/// everything else on the card stays private.
pub fn resolve_media_path(sd: &Path, rel: &str) -> Result<PathBuf, String> {
    let cleaned = path_clean(&format!("/{rel}"));
    let rel = cleaned.trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") {
        return Err("invalid path".into());
    }
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        [name] if valid_gps_name(name) => {}
        [cat, folder, file] if valid_category(cat) => {
            let folder = folder.strip_prefix(".s_").unwrap_or(folder);
            if folder != "Front" && folder != "Back" {
                return Err("invalid folder".into());
            }
            if media_kind(file).is_empty() || file.starts_with('.') {
                return Err("invalid file".into());
            }
        }
        _ => return Err("path not allowed".into()),
    }
    Ok(sd.join(rel))
}

/// Removes a recording and its preview companion. Refuses files the recorder
/// may still be writing (modified in the last 90 s while recording).
pub fn delete_media(sd: &Path, rel: &str, recording: bool, now: SystemTime) -> Result<(), String> {
    let full = resolve_media_path(sd, rel)?;
    let cleaned = path_clean(&format!("/{rel}"));
    let parts: Vec<&str> = cleaned.trim_start_matches('/').split('/').collect();
    if parts.len() != 3 || parts[1].starts_with(".s_") {
        return Err("only recordings can be deleted".into());
    }
    let md = std::fs::metadata(&full).map_err(|e| path_err("stat", &full, &e))?;
    if recording {
        let fresh = match md.modified().map(|m| now.duration_since(m)) {
            Ok(Ok(age)) => age < Duration::from_secs(90),
            _ => true, // modified in the future (or unknown): treat as fresh
        };
        if fresh {
            return Err("file is still being recorded".into());
        }
    }
    std::fs::remove_file(&full).map_err(|e| path_err("remove", &full, &e))?;
    let sub = sd
        .join(parts[0])
        .join(format!(".s_{}", parts[1]))
        .join(parts[2]);
    if sub.exists() {
        let _ = std::fs::remove_file(sub);
    }
    Ok(())
}

/// Reads the duration from mvhd in moov without loading the file.
pub fn mp4_duration(name: &Path) -> Result<f64, String> {
    let f = File::open(name).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let size = i64::try_from(size).map_err(|e| e.to_string())?;
    let (moov, msize) = find_box(&f, 0, size, b"moov")?;
    let end = moov.checked_add(msize).ok_or("bad box size")?;
    let (mvhd, _) = find_box(&f, moov, end, b"mvhd")?;
    let mut hdr = [0u8; 32];
    f.read_exact_at(&mut hdr, mvhd as u64)
        .map_err(|e| e.to_string())?;
    let (ts, dur) = if hdr[0] == 1 {
        let ts = u32::from_be_bytes(hdr[20..24].try_into().unwrap_or_default());
        let dur = u64::from_be_bytes(hdr[24..32].try_into().unwrap_or_default());
        (ts, dur as f64)
    } else {
        let ts = u32::from_be_bytes(hdr[12..16].try_into().unwrap_or_default());
        let dur = u32::from_be_bytes(hdr[16..20].try_into().unwrap_or_default());
        (ts, f64::from(dur))
    };
    if ts == 0 {
        return Err("zero timescale".into());
    }
    Ok(dur / f64::from(ts))
}

/// Scans sibling boxes in [start, end) and returns the payload offset and
/// payload size of the first box of type `typ` (32- and 64-bit sizes).
pub fn find_box(f: &File, start: i64, end: i64, typ: &[u8; 4]) -> Result<(i64, i64), String> {
    let mut h = [0u8; 16];
    let mut off = start;
    while off.checked_add(8).is_some_and(|e| e <= end) {
        if off < 0 {
            return Err("negative offset".into());
        }
        f.read_exact_at(&mut h[..8], off as u64)
            .map_err(|e| e.to_string())?;
        let mut size = i64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let mut hdr = 8i64;
        match size {
            1 => {
                f.read_exact_at(&mut h[8..16], off as u64 + 8)
                    .map_err(|e| e.to_string())?;
                size = u64::from_be_bytes(h[8..16].try_into().unwrap_or_default()) as i64;
                hdr = 16;
            }
            0 => size = end - off,
            _ => {}
        }
        if size < hdr {
            return Err("bad box size".into());
        }
        if &h[4..8] == typ {
            return Ok((off + hdr, size - hdr));
        }
        off = off.checked_add(size).ok_or("bad box size")?;
    }
    Err(format!("box {} not found", String::from_utf8_lossy(typ)))
}

#[derive(Serialize, Debug)]
pub struct FolderSummary {
    pub category: &'static str,
    pub camera: &'static str,
    pub count: u64,
    pub bytes: u64,
}

/// Count and size of every category/camera folder, sorted by category then
/// camera.
pub fn summarize_media(sd: &Path) -> Vec<FolderSummary> {
    let mut out = Vec::new();
    for c in CATEGORIES {
        for (cam, dir) in [("front", "Front"), ("rear", "Back")] {
            let mut fs = FolderSummary {
                category: c,
                camera: cam,
                count: 0,
                bytes: 0,
            };
            if let Ok(entries) = std::fs::read_dir(sd.join(c).join(dir)) {
                for e in entries.filter_map(Result::ok) {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if e.file_type().is_ok_and(|t| t.is_dir())
                        || media_kind(&name).is_empty()
                        || name.starts_with('.')
                    {
                        continue;
                    }
                    fs.count += 1;
                    if let Ok(md) = e.metadata() {
                        fs.bytes += md.len();
                    }
                }
            }
            out.push(fs);
        }
    }
    out.sort_by(|a, b| a.category.cmp(b.category).then(a.camera.cmp(b.camera)));
    out
}
