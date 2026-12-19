//! Rear clips that play in macOS Quick Look.
//!
//! The stock recorder writes each rear clip with two video tracks: the 1080p H.265 track
//! (enabled) and a 640×360 H.264 track whose `tkhd` "enabled" flag is clear. macOS Finder's
//! Quick Look shows only a still for such a file (checked 19 Dec 2026 on the owner's clips:
//! the same file with that track removed plays, and so does the original with only the
//! track's box type changed). AVFoundation and ffmpeg play the original either way.
//!
//! The fix changes the 4-byte box type of each disabled extra video track from `trak` to
//! `free`, in place, so players skip it. The file keeps its size, `mdat` and every other
//! byte; its modified time is put back afterwards, so the loop order and download `ETag`s
//! stay as they were. A clip still being written, or one with an Incident manifest (whose
//! hashes cover the file's bytes), is left alone.

use std::fs::{File, FileTimes, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dtt_core::media::{Camera, Category, ClipName};

use crate::state::AppState;

/// Largest `moov` this reads (stock clips have about 40 KB).
const MAX_MOOV: u64 = 8 << 20;
/// Top-level boxes scanned before giving up on finding `moov`.
const MAX_TOP_BOXES: usize = 64;
/// First scan this long after start, then every [`PERIOD`].
const FIRST_SCAN: Duration = Duration::from_secs(30);
const PERIOD: Duration = Duration::from_secs(60);
/// Pause between two patched files, so a full card is worked through gently.
const PAUSE: Duration = Duration::from_millis(20);

/// Box header at `off` in `buf`: (box size, type, header length). `None` if malformed.
fn header(buf: &[u8], off: usize) -> Option<(usize, [u8; 4], usize)> {
    let h = buf.get(off..off + 8)?;
    let typ = [h[4], h[5], h[6], h[7]];
    let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
    let (size, hdr) = match size {
        0 => ((buf.len() - off) as u64, 8),
        1 => {
            let b = buf.get(off + 8..off + 16)?;
            (u64::from_be_bytes(b.try_into().ok()?), 16)
        }
        s => (s, 8),
    };
    let size = usize::try_from(size).ok()?;
    if size < hdr || off.checked_add(size)? > buf.len() {
        return None;
    }
    Some((size, typ, hdr))
}

/// Children of the box payload `buf[start..end]`: (offset of the box, type, payload range).
fn children(buf: &[u8], start: usize, end: usize) -> Vec<(usize, [u8; 4], usize, usize)> {
    let mut v = Vec::new();
    let mut off = start;
    let slice = &buf[..end];
    while off + 8 <= end {
        let Some((size, typ, hdr)) = header(slice, off) else {
            break;
        };
        v.push((off, typ, off + hdr, off + size));
        off += size;
    }
    v
}

fn child(buf: &[u8], start: usize, end: usize, typ: &[u8; 4]) -> Option<(usize, usize)> {
    children(buf, start, end)
        .into_iter()
        .find(|c| &c.1 == typ)
        .map(|c| (c.2, c.3))
}

/// A track in `moov`: where its box starts, and whether it is an enabled video track.
struct Track {
    off: usize,
    video: bool,
    enabled: bool,
}

fn track(buf: &[u8], off: usize, start: usize, end: usize) -> Option<Track> {
    let (tkhd, _) = child(buf, start, end, b"tkhd")?;
    // Full box: version (1 byte), flags (3 bytes); flag 0x1 = track enabled.
    let flags = buf.get(tkhd + 1..tkhd + 4)?;
    let enabled = flags[2] & 1 != 0;
    let (mdia, mdia_end) = child(buf, start, end, b"mdia")?;
    let (hdlr, _) = child(buf, mdia, mdia_end, b"hdlr")?;
    // version/flags (4), pre_defined (4), handler_type (4).
    let handler = buf.get(hdlr + 8..hdlr + 12)?;
    Some(Track {
        off,
        video: handler == b"vide",
        enabled,
    })
}

/// Offsets (within `moov`) of the `trak` boxes to hide: disabled video tracks, when at
/// least one enabled video track stays.
fn tracks_to_hide(moov: &[u8]) -> Vec<usize> {
    let tracks: Vec<Track> = children(moov, 0, moov.len())
        .into_iter()
        .filter(|c| &c.1 == b"trak")
        .filter_map(|c| track(moov, c.0, c.2, c.3))
        .collect();
    if !tracks.iter().any(|t| t.video && t.enabled) {
        return Vec::new();
    }
    tracks
        .iter()
        .filter(|t| t.video && !t.enabled)
        .map(|t| t.off)
        .collect()
}

/// File offset and payload of the top-level `moov` box.
fn read_moov(f: &File) -> io::Result<Option<(u64, Vec<u8>)>> {
    let len = f.metadata()?.len();
    let mut off = 0u64;
    let mut h = [0u8; 16];
    for _ in 0..MAX_TOP_BOXES {
        if off + 8 > len {
            return Ok(None);
        }
        f.read_exact_at(&mut h[..8], off)?;
        let mut size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let mut hdr = 8;
        if size == 1 {
            f.read_exact_at(&mut h[8..16], off + 8)?;
            size = u64::from_be_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
            hdr = 16;
        } else if size == 0 {
            size = len - off;
        }
        if size < hdr || off.saturating_add(size) > len {
            return Ok(None);
        }
        if &h[4..8] == b"moov" {
            if size - hdr > MAX_MOOV {
                return Ok(None);
            }
            let mut buf = vec![0u8; (size - hdr) as usize];
            f.read_exact_at(&mut buf, off + hdr)?;
            return Ok(Some((off + hdr, buf)));
        }
        off += size;
    }
    Ok(None)
}

/// Hides the disabled extra video tracks of the MP4 at `path`. Returns how many were hidden
/// (0 when the file has none, or is not a recognisable MP4). Idempotent.
pub fn hide_disabled_video_tracks(path: &Path) -> io::Result<usize> {
    let f = OpenOptions::new().read(true).write(true).open(path)?;
    let md = f.metadata()?;
    let Some((moov_at, moov)) = read_moov(&f)? else {
        return Ok(0);
    };
    let hide = tracks_to_hide(&moov);
    if hide.is_empty() {
        return Ok(0);
    }
    for &off in &hide {
        // The box type follows the 4-byte size in both header forms.
        f.write_all_at(b"free", moov_at + off as u64 + 4)?;
    }
    f.sync_data()?;
    let mut times = FileTimes::new();
    if let Ok(m) = md.modified() {
        times = times.set_modified(m);
    }
    if let Ok(a) = md.accessed() {
        times = times.set_accessed(a);
    }
    // Best effort: the fix itself is done even if the card refuses the times.
    let _ = f.set_times(times);
    Ok(hide.len())
}

/// True for a closed rear `.mp4` recording that has no Incident manifest.
fn due(sd: &Path, category: Category, name: &str, md: &std::fs::Metadata, rec: bool) -> bool {
    let Ok(c) = ClipName::parse(name) else {
        return false;
    };
    c.camera == Camera::Rear
        && c.ext.eq_ignore_ascii_case("mp4")
        && md.is_file()
        && !crate::v1::files::growing(md, rec)
        && !c
            .manifest_paths(category)
            .0
            .split('/')
            .fold(sd.to_path_buf(), |p, s| p.join(s))
            .exists()
}

/// Applies the fix to one recording if it is due (download path).
pub fn fix_if_due(sd: &Path, category: Category, camera: Camera, name: &str, rec: bool) {
    if camera != Camera::Rear {
        return;
    }
    let path = sd.join(category.folder()).join(camera.folder()).join(name);
    let Ok(md) = std::fs::metadata(&path) else {
        return;
    };
    if due(sd, category, name, &md, rec)
        && let Err(e) = hide_disabled_video_tracks(&path)
    {
        crate::logx::log(&format!("rearfix {}: {e}", path.display()));
    }
}

/// One pass over every rear folder. `seen` holds (name, size, mtime) of files already
/// checked, so each file is read once.
fn scan(s: &AppState, seen: &mut std::collections::HashSet<(String, u64, i128)>) -> usize {
    let v1 = &s.v1;
    if !v1.dev.sd_mounted() {
        return 0;
    }
    let sd = v1.dev.sd_root().to_path_buf();
    let _io = crate::v1::files::IdleIo::enter();
    let mut fixed = 0;
    let mut next = std::collections::HashSet::new();
    for cat in Category::ALL {
        let dir = sd.join(cat.folder()).join(Camera::Rear.folder());
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            if crate::v1::files::sd_slow(v1) {
                return fixed; // the recorder needs the card; carry on next pass
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(md) = e.metadata() else { continue };
            let mtime = md
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as i128);
            let key = (name.clone(), md.len(), mtime);
            if seen.contains(&key) {
                next.insert(key);
                continue;
            }
            let (rec, _) = v1.dev.recording();
            if !due(&sd, cat, &name, &md, rec) {
                continue; // checked again next pass (it may close, or lose its manifest)
            }
            match hide_disabled_video_tracks(&e.path()) {
                Ok(n) => {
                    if n > 0 {
                        fixed += 1;
                        std::thread::sleep(PAUSE);
                    }
                    next.insert(key);
                }
                Err(err) => {
                    crate::logx::log(&format!("rearfix {}: {err}", e.path().display()));
                }
            }
        }
    }
    *seen = next;
    fixed
}

/// Starts the background pass: 30 s after start, then every minute.
pub fn start(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_SCAN).await;
        let mut seen = std::collections::HashSet::new();
        loop {
            let st = state.clone();
            let res = tokio::task::spawn_blocking(move || {
                let n = scan(&st, &mut seen);
                (n, seen)
            })
            .await;
            match res {
                Ok((n, s)) => {
                    seen = s;
                    if n > 0 {
                        crate::logx::log(&format!("rearfix: {n} rear clip(s) fixed"));
                    }
                }
                Err(_) => seen = std::collections::HashSet::new(),
            }
            tokio::time::sleep(PERIOD).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(typ);
        v.extend_from_slice(payload);
        v
    }

    fn trak(handler: &[u8; 4], enabled: bool) -> Vec<u8> {
        let mut tkhd = vec![0, 0, 0, if enabled { 3 } else { 2 }];
        tkhd.extend_from_slice(&[0u8; 80]);
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0u8; 13]);
        let mdia = bx(
            b"mdia",
            &[bx(b"mdhd", &[0u8; 24]), bx(b"hdlr", &hdlr)].concat(),
        );
        bx(b"trak", &[bx(b"tkhd", &tkhd), mdia].concat())
    }

    /// The stock rear layout: ftyp, free, moov (two video tracks, audio, meta), free, mdat,
    /// and a zero-size tail box.
    fn stock_like(second_enabled: bool) -> Vec<u8> {
        let moov = bx(
            b"moov",
            &[
                bx(b"mvhd", &[0u8; 100]),
                trak(b"vide", true),
                trak(b"vide", second_enabled),
                trak(b"soun", true),
                trak(b"meta", false),
            ]
            .concat(),
        );
        let mut f = [
            bx(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41"),
            bx(b"free", &[0u8; 40]),
            moov,
            bx(b"free", &[0u8; 16]),
            bx(b"mdat", &[7u8; 64]),
        ]
        .concat();
        f.extend_from_slice(&[0u8; 32]); // size-0 tail
        f
    }

    fn tmp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rearfix-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("clip.mp4");
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn hides_only_the_disabled_second_video_track() {
        let orig = stock_like(false);
        let p = tmp("hide", &orig);
        let before = std::fs::metadata(&p).unwrap().modified().unwrap();
        assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 1);
        let after = std::fs::read(&p).unwrap();
        assert_eq!(after.len(), orig.len());
        let diff: Vec<usize> = (0..orig.len()).filter(|&i| orig[i] != after[i]).collect();
        // "trak" -> "free" differs in t/a/k (the r is shared).
        assert_eq!(diff.len(), 3);
        let at = diff[0];
        assert_eq!(&after[at..at + 4], b"free");
        assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), before);
        // Idempotent, and the enabled video, audio and meta tracks stay.
        assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 0);
        let f = File::open(&p).unwrap();
        let (_, moov) = read_moov(&f).unwrap().unwrap();
        let types: Vec<[u8; 4]> = children(&moov, 0, moov.len()).iter().map(|c| c.1).collect();
        assert_eq!(types.iter().filter(|t| *t == b"trak").count(), 3);
    }

    #[test]
    fn leaves_files_without_a_disabled_video_track() {
        let orig = stock_like(true);
        let p = tmp("keep", &orig);
        assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 0);
        assert_eq!(std::fs::read(&p).unwrap(), orig);
    }

    #[test]
    fn ignores_non_mp4_and_truncated_files() {
        let p = tmp("junk", b"not an mp4 at all, just text");
        assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 0);
        let mut cut = stock_like(false);
        cut.truncate(120); // inside moov
        let p = tmp("cut", &cut);
        assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 0);
        assert_eq!(std::fs::read(&p).unwrap(), cut);
    }
}

/// Real-clip check, run by hand: `DTT_REARFIX_SAMPLE=/path/copy.mp4 cargo test -p camweb
/// rearfix -- --ignored` (patches that copy in place).
#[cfg(test)]
#[test]
#[ignore = "needs a stock rear clip copy in DTT_REARFIX_SAMPLE"]
fn real_stock_rear_clip() {
    let p = std::path::PathBuf::from(std::env::var("DTT_REARFIX_SAMPLE").unwrap());
    assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 1);
    assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 0);
}
