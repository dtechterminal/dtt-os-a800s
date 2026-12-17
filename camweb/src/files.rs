//! Recordings on the SD card: the folder summary, media kinds and the MP4 duration reader.
//! Names and paths are parsed by `dtt_core::media` (see `v1::files`).

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::Path;

use serde::Serialize;

use crate::httputil::path_ext;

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

pub fn media_kind(name: &str) -> &'static str {
    match path_ext(name).to_lowercase().as_str() {
        ".mp4" | ".ts" | ".mov" => "video",
        ".jpg" | ".jpeg" => "photo",
        _ => "",
    }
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
