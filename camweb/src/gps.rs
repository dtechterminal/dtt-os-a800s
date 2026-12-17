//! GPS logs in the SD root (`GPSData*.txt`): listing and reading points.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::for_core::gps_log::{GpsPoint, downsample, parse_line};
use crate::sys::{mtime_secs, path_err};

/// `^GPSData[0-9A-Za-z_-]*\.txt$`.
pub fn valid_gps_name(name: &str) -> bool {
    name.strip_prefix("GPSData")
        .and_then(|r| r.strip_suffix(".txt"))
        .is_some_and(|mid| {
            mid.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

#[derive(Serialize, Debug)]
pub struct GpsFile {
    pub name: String,
    pub size: u64,
    pub modified: i64,
}

/// GPS logs, newest name first.
pub fn list_gps_files(sd: &Path) -> Result<Vec<GpsFile>, String> {
    let entries = std::fs::read_dir(sd).map_err(|e| path_err("open", sd, &e))?;
    let mut out = Vec::new();
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().is_ok_and(|t| t.is_dir()) || !valid_gps_name(&name) {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        let modified = md.modified().ok().and_then(mtime_secs).unwrap_or(0);
        out.push(GpsFile {
            name,
            size: md.len(),
            modified,
        });
    }
    out.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(out)
}

/// Lines longer than this fail the read (bufio.Scanner's 1 MiB token limit).
const MAX_LINE: usize = 1 << 20;

/// Reads a GPS log, downsampled evenly to `max_points` (0 = all).
pub fn parse_gps_file(name: &Path, max_points: usize) -> Result<Vec<GpsPoint>, String> {
    let f = std::fs::File::open(name).map_err(|e| path_err("open", name, &e))?;
    let mut r = BufReader::new(f);
    let mut pts = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = r
            .read_until(b'\n', &mut line)
            .map_err(|e| path_err("read", name, &e))?;
        if n == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.len() > MAX_LINE {
            return Err("bufio.Scanner: token too long".into());
        }
        if let Some(p) = parse_line(&String::from_utf8_lossy(&line)) {
            pts.push(p);
        }
    }
    Ok(downsample(pts, max_points))
}

/// Path of a GPS log by name, if the name is allowed.
pub fn gps_path(sd: &Path, name: &str) -> Option<PathBuf> {
    valid_gps_name(name).then(|| sd.join(name))
}
