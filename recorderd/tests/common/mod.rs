//! Shared test helpers: temp dirs, the media cache, ffprobe.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use recorderd::hal::sim::{VideoSpec, ffprobe};
use recorderd::simulation::SimSpec;

/// A fresh directory under the target's temp dir.
pub fn tempdir(tag: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{tag}-{}", dtt_core::encoding::random_id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Generated media, shared by all tests (cached across runs).
pub fn media() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("media")
}

/// A small, fast simulation spec: 640×360 front, 320×180 low, 640×360 rear at 30 fps.
pub fn spec(seconds: u64) -> SimSpec {
    let mut s = SimSpec::small(&media(), seconds);
    let v = |w, h, pattern: &str| VideoSpec {
        width: w,
        height: h,
        fps: 30,
        seconds: 4,
        pattern: pattern.into(),
    };
    s.front = v(640, 360, "testsrc2");
    s.front_low = Some(v(320, 180, "testsrc2"));
    s.rear = Some(v(640, 360, "testsrc"));
    s
}

/// What ffprobe says about a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// Codec names per stream (e.g. `hevc`, `aac`).
    pub codecs: Vec<String>,
    /// Decoded video frames (`-count_frames`).
    pub video_frames: u64,
}

/// Runs ffprobe with decoding; panics with its output if it reports any error.
pub fn probe(path: &Path) -> Probe {
    let out = Command::new(ffprobe())
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=codec_type,codec_name,nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success() && stderr.trim().is_empty(),
        "ffprobe {}: {stderr}",
        path.display()
    );
    let mut p = Probe {
        codecs: Vec::new(),
        video_frames: 0,
    };
    for line in stdout.lines() {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 3 {
            continue;
        }
        p.codecs.push(f[0].to_owned());
        if f[1] == "video" {
            p.video_frames = f[2].parse().unwrap_or(0);
        }
    }
    p
}

/// Every `.mp4` under a directory.
pub fn mp4s(root: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    fn walk(d: &Path, v: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, v);
                } else if p.extension().is_some_and(|x| x == "mp4") {
                    v.push(p);
                }
            }
        }
    }
    walk(root, &mut v);
    v.sort();
    v
}
