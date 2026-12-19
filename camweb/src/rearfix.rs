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
//!
//! In Phase 1 camweb cannot write the card (the stock recorder mounts it root-only), so:
//! downloads get the same 4 bytes changed in the stream ([`download_patches`], [`apply`]),
//! and the card itself is fixed by `camweb rearfix`, a separate service with only the file
//! capabilities it needs and no network ([`run`]).

use std::fs::{File, FileTimes, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::time::Duration;

use dtt_core::media::{Camera, Category, ClipName};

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

/// File offsets of the box-type fields to rewrite (`trak` -> `free`) in the MP4 at `path`,
/// read-only. Empty when the file has no disabled extra video track.
pub fn hide_offsets(path: &Path) -> io::Result<Vec<u64>> {
    let f = File::open(path)?;
    let Some((moov_at, moov)) = read_moov(&f)? else {
        return Ok(Vec::new());
    };
    // The box type follows the 4-byte size in both header forms.
    Ok(tracks_to_hide(&moov)
        .into_iter()
        .map(|off| moov_at + off as u64 + 4)
        .collect())
}

/// Writes `free` over each patched box type that overlaps `buf`, which holds the file's
/// bytes from offset `pos`. Used to serve a fixed download without writing the card.
pub fn apply(buf: &mut [u8], pos: u64, patches: &[u64]) {
    let end = pos + buf.len() as u64;
    for &at in patches {
        for (i, &b) in b"free".iter().enumerate() {
            let o = at + i as u64;
            if o >= pos && o < end {
                buf[(o - pos) as usize] = b;
            }
        }
    }
}

/// A file this recently modified may still be written by the recorder (as camweb's 90 s
/// rule); the fix waits for it.
fn settled(md: &std::fs::Metadata) -> bool {
    md.modified()
        .ok()
        .and_then(|m| std::time::SystemTime::now().duration_since(m).ok())
        .is_some_and(|age| age >= crate::v1::files::IN_USE_WINDOW)
}

/// True for a settled rear `.mp4` recording that has no Incident manifest (whose hashes
/// cover the file's bytes, so it must stay byte for byte as recorded).
fn due(sd: &Path, category: Category, name: &str, md: &std::fs::Metadata) -> bool {
    let Ok(c) = ClipName::parse(name) else {
        return false;
    };
    c.camera == Camera::Rear
        && c.ext.eq_ignore_ascii_case("mp4")
        && md.is_file()
        && settled(md)
        && !c
            .manifest_paths(category)
            .0
            .split('/')
            .fold(sd.to_path_buf(), |p, s| p.join(s))
            .exists()
}

/// Patches for serving one recording (camweb's download path; camweb itself cannot write
/// the card in Phase 1). Empty when the file is not due or has nothing to hide.
pub fn download_patches(sd: &Path, category: Category, camera: Camera, name: &str) -> Vec<u64> {
    if camera != Camera::Rear {
        return Vec::new();
    }
    let path = sd.join(category.folder()).join(camera.folder()).join(name);
    match std::fs::metadata(&path) {
        Ok(md) if due(sd, category, name, &md) => hide_offsets(&path).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// (name, size, mtime in ns) of a file already handled, fixed or failed.
type Seen = std::collections::HashSet<(String, u64, i128)>;

/// One pass over every rear folder. Each file is read once until it changes; a file that
/// fails is not retried until it changes either. Returns (fixed, failed, first error).
fn scan(sd: &Path, seen: &mut Seen) -> (usize, usize, Option<String>) {
    let mut fixed = 0;
    let mut failed = 0;
    let mut first_err = None;
    let mut next = Seen::new();
    for cat in Category::ALL {
        let dir = sd.join(cat.folder()).join(Camera::Rear.folder());
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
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
            if !due(sd, cat, &name, &md) {
                continue; // checked again next pass (it may settle, or lose its manifest)
            }
            match hide_disabled_video_tracks(&e.path()) {
                Ok(n) => {
                    if n > 0 {
                        fixed += 1;
                        std::thread::sleep(PAUSE);
                    }
                }
                Err(err) => {
                    failed += 1;
                    first_err.get_or_insert_with(|| format!("{}: {err}", e.path().display()));
                }
            }
            next.insert(key);
        }
    }
    *seen = next;
    (fixed, failed, first_err)
}

/// True when `sd` is a mount point (the recorder mounts the card itself in Phase 1).
fn mounted(sd: &Path) -> bool {
    let Ok(m) = std::fs::read_to_string("/proc/mounts") else {
        return false;
    };
    let want = sd.to_string_lossy();
    m.lines()
        .any(|l| l.split_whitespace().nth(1).is_some_and(|p| p == want))
}

/// One pass when the card is mounted, logged. False when it is not mounted.
fn pass(sd: &Path, seen: &mut Seen) -> bool {
    if !mounted(sd) {
        seen.clear();
        return false;
    }
    let (fixed, failed, err) = scan(sd, seen);
    if fixed > 0 {
        crate::logx::log(&format!("rearfix: {fixed} rear clip(s) fixed"));
    }
    if let Some(e) = err {
        crate::logx::log(&format!(
            "rearfix: {failed} rear clip(s) failed, first: {e}"
        ));
    }
    true
}

/// `camweb rearfix [--once] [--sd DIR]`: the card-side fix as its own service. camweb's own
/// user cannot write the card (the stock recorder mounts it root-only), so the supervisor
/// runs this mode as user `sdfix` with CAP_DAC_OVERRIDE and CAP_FOWNER only, and no network.
/// Runs at idle I/O priority. With `--once` (the shipped services.toml: a oneshot the
/// supervisor starts once per boot, after recording has settled) it makes one pass and exits
/// 0, also when no card is mounted; without it, 30 s after start, then every minute.
pub fn run(args: &[String]) -> std::process::ExitCode {
    let mut sd = std::path::PathBuf::from("/mnt/mmc");
    let mut once = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.clone().next()) {
            ("--once", _) => once = true,
            ("--sd", Some(v)) => {
                sd = v.into();
                it.next();
            }
            _ => {
                eprintln!("usage: camweb rearfix [--once] [--sd DIR]");
                return std::process::ExitCode::from(2);
            }
        }
    }
    let _io = crate::v1::files::IdleIo::enter();
    let mut seen = Seen::new();
    if once {
        if !pass(&sd, &mut seen) {
            crate::logx::log(&format!(
                "rearfix: {} not mounted, nothing to do",
                sd.display()
            ));
        }
        return std::process::ExitCode::SUCCESS;
    }
    std::thread::sleep(FIRST_SCAN);
    loop {
        pass(&sd, &mut seen);
        std::thread::sleep(PERIOD);
    }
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
    fn streamed_patch_equals_the_file_patch_at_any_chunk_size() {
        let orig = stock_like(false);
        let p = tmp("stream", &orig);
        let patches = hide_offsets(&p).unwrap();
        assert_eq!(patches.len(), 1);
        hide_disabled_video_tracks(&p).unwrap();
        let fixed = std::fs::read(&p).unwrap();
        for chunk in [1usize, 2, 3, 5, 7, 64, 4096] {
            let mut out = Vec::new();
            for (i, c) in orig.chunks(chunk).enumerate() {
                let mut b = c.to_vec();
                apply(&mut b, (i * chunk) as u64, &patches);
                out.extend_from_slice(&b);
            }
            assert_eq!(out, fixed, "chunk {chunk}");
        }
        // A range that starts inside the patched field.
        let at = patches[0] as usize;
        let mut b = orig[at + 2..at + 10].to_vec();
        apply(&mut b, (at + 2) as u64, &patches);
        assert_eq!(&b[..], &fixed[at + 2..at + 10]);
    }

    #[test]
    fn fresh_files_are_not_due() {
        let dir = std::env::temp_dir().join(format!("rearfix-{}-due", std::process::id()));
        let back = dir.join("Normal").join("Back");
        std::fs::create_dir_all(&back).unwrap();
        let name = "NO20261213-212416-082023B.mp4";
        std::fs::write(back.join(name), stock_like(false)).unwrap();
        // Just written: still inside the recorder's 90 s window.
        assert!(download_patches(&dir, Category::Normal, Camera::Rear, name).is_empty());
        let old = std::time::SystemTime::now() - Duration::from_secs(600);
        File::options()
            .write(true)
            .open(back.join(name))
            .unwrap()
            .set_times(FileTimes::new().set_modified(old))
            .unwrap();
        assert_eq!(
            download_patches(&dir, Category::Normal, Camera::Rear, name).len(),
            1
        );
        assert!(download_patches(&dir, Category::Normal, Camera::Front, name).is_empty());
    }

    #[test]
    fn leaves_files_without_a_disabled_video_track() {
        let orig = stock_like(true);
        let p = tmp("keep", &orig);
        assert_eq!(hide_disabled_video_tracks(&p).unwrap(), 0);
        assert_eq!(std::fs::read(&p).unwrap(), orig);
    }

    #[test]
    fn once_without_a_card_exits_at_once() {
        // The oneshot service: one pass, exit 0 even with nothing mounted; no 30 s wait.
        let d = std::env::temp_dir().join(format!("rearfix-once-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let t = std::time::Instant::now();
        let args = ["--once".to_string(), "--sd".into(), d.display().to_string()];
        assert_eq!(run(&args), std::process::ExitCode::SUCCESS);
        assert!(t.elapsed() < Duration::from_secs(5));
        assert_eq!(
            run(&["--bogus".to_string()]),
            std::process::ExitCode::from(2)
        );
        let _ = std::fs::remove_dir_all(&d);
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
