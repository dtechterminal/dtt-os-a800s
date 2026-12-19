//! `recorderd ab-crops`: the picture A/B harness, Mac side.
//!
//! Takes the clips `recorderd ab-test` wrote (`<n>-<variant>.h265`), picks the same frame of
//! each, and writes side-by-side crops at 100 % (no scaling), left to right in variant order:
//! `crops-centre.png`, `crops-edge.png` (left edge, mid height: lens fall-off) and
//! `crops-corner.png` (top right), plus each full frame and `crops.json` naming the order.
//! Needs `ffmpeg` on the PATH.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// Crop size, pixels (100 %).
const CW: u32 = 640;
/// Crop height.
const CH: u32 = 360;

fn ffmpeg(args: &[&str]) -> io::Result<()> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "ffmpeg {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// The clips of a run, in variant order.
pub fn clips(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut v: Vec<(u32, String, PathBuf)> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let stem = p.file_stem()?.to_str()?.to_owned();
            if p.extension()? != "h265" {
                return None;
            }
            let (n, name) = stem.split_once('-')?;
            Some((n.parse().ok()?, name.to_owned(), p))
        })
        .collect();
    v.sort();
    Ok(v.into_iter().map(|(_, n, p)| (n, p)).collect())
}

/// Crop windows `(name, x, y)` for a `w`×`h` frame.
pub fn regions(w: u32, h: u32) -> [(&'static str, u32, u32); 3] {
    [
        (
            "centre",
            (w.saturating_sub(CW)) / 2,
            (h.saturating_sub(CH)) / 2,
        ),
        ("edge", 0, (h.saturating_sub(CH)) / 2),
        ("corner", w.saturating_sub(CW), 0),
    ]
}

/// Makes the crops of the run in `dir` from frame `frame` of each clip.
pub fn run(dir: &Path, frame: u32, w: u32, h: u32) -> io::Result<Value> {
    let clips = clips(dir)?;
    if clips.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no <n>-<variant>.h265 clips",
        ));
    }
    let mut frames = Vec::new();
    for (name, p) in &clips {
        let png = dir.join(format!("frame-{name}.png"));
        ffmpeg(&[
            "-i",
            &p.to_string_lossy(),
            "-vf",
            &format!("select=eq(n\\,{frame})"),
            "-frames:v",
            "1",
            "-update",
            "1",
            &png.to_string_lossy(),
        ])?;
        frames.push(png);
    }
    let mut outputs = Vec::new();
    for (region, x, y) in regions(w, h) {
        let out = dir.join(format!("crops-{region}.png"));
        let mut args: Vec<String> = Vec::new();
        for f in &frames {
            args.push("-i".into());
            args.push(f.to_string_lossy().into_owned());
        }
        let mut graph = String::new();
        for i in 0..frames.len() {
            // A 4-pixel black gutter between variants.
            graph.push_str(&format!(
                "[{i}]crop={CW}:{CH}:{x}:{y},pad={}:{CH}:0:0:black[c{i}];",
                CW + 4
            ));
        }
        if frames.len() == 1 {
            graph.push_str("[c0]null[o]");
        } else {
            for i in 0..frames.len() {
                graph.push_str(&format!("[c{i}]"));
            }
            graph.push_str(&format!("hstack=inputs={}[o]", frames.len()));
        }
        args.extend([
            "-filter_complex".into(),
            graph,
            "-map".into(),
            "[o]".into(),
            "-frames:v".into(),
            "1".into(),
            "-update".into(),
            "1".into(),
            out.to_string_lossy().into_owned(),
        ]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        ffmpeg(&refs)?;
        outputs.push(json!({"region": region, "x": x, "y": y, "file": out.file_name().map(|n| n.to_string_lossy().into_owned())}));
    }
    let index = json!({
        "frame": frame,
        "crop": [CW, CH],
        "order_left_to_right": clips.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        "crops": outputs,
    });
    std::fs::write(
        dir.join("crops.json"),
        serde_json::to_vec_pretty(&index).unwrap_or_default(),
    )?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_fit_4k() {
        for (_, x, y) in regions(3840, 2160) {
            assert!(x + CW <= 3840 && y + CH <= 2160);
        }
        assert_eq!(regions(3840, 2160)[0], ("centre", 1600, 900));
    }

    #[test]
    fn crops_from_generated_clips() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("abcrops-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, name) in ["stock", "sharper"].iter().enumerate() {
            ffmpeg(&[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=1",
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error",
                "-f",
                "hevc",
                &dir.join(format!("{i}-{name}.h265")).to_string_lossy(),
            ])
            .unwrap();
        }
        let r = run(&dir, 10, 1280, 720).unwrap();
        assert_eq!(r["order_left_to_right"], json!(["stock", "sharper"]));
        assert!(dir.join("crops-centre.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
