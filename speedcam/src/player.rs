//! Sound out of the camera's speaker, in either boot type. speedcamd never touches the audio
//! hardware itself: the recorder of the boot owns the speaker (MI_AO device 0).
//!
//! **cardv boots** ([`Output::Cardv`]): speedcamd writes its sentence as a 16 kHz mono PCM WAV
//! to tmpfs and asks cardv to play it over its control FIFO, exactly as the stock UI did for
//! its button clicks (docs/CONTRACTS.md "Speed cameras", "Audio through cardv"):
//!
//! ```text
//! AoVol <dB>                 volume of every cardv sound; -100 is cardv's "volume off"
//! audioplay 1 <abs path>     queue a WAV (priority 1, the stock UI's)
//! ```
//!
//! Rules, from cardv's code:
//! - a path with a `/` is played as given; a bare name would be looked up in a language folder;
//! - priorities above 2 are dropped, 0–2 are queued; the same path already queued is not
//!   queued twice (so files rotate through a ring of [`RING`] names);
//! - some names are commands, not sounds: `Power_Off.wav` powers the camera off,
//!   `Factory_reset_Please_restart_device.wav` saves and reboots, `AOOpen`/`AOClose` open and
//!   close the speaker. [`safe_path`] refuses anything but our own ring names, so none of
//!   those can ever be sent.
//!
//! The FIFO is opened non-blocking for each command: when cardv is not running, nothing is
//! sent and nothing waits.
//!
//! **recorderd boots** ([`Output::Recorderd`], the recorder switch): there is no cardv. The
//! WAV goes to recorderd's audio socket (`/tmp/recorderd-audio.sock`, speedcam/README.md
//! "recorderd audio socket"): one JSON line `{"op":"play","volume":V,"bytes":N}` and the N
//! bytes of the WAV, one JSON line back. Until recorderd serves it (docs/RECORDERD-VALIDATION.md
//! G3) the connection fails and the alert is on the screen only (logged once).
//!
//! Every FIFO command is one complete line in one `write()` ([`send`]): cardv handles only the
//! first line of each read, so two commands that reach it in one read lose the second (seen on
//! the camera: `AoVol` and `audioplay` written back to back, the sound never played).
//!
//! **Volume** (speedcam/README.md "Volume"): the alert is never louder than the user's speaker
//! volume, and by default never plays when it is off.
//! - cardv: the stock *Speaker volume* (nvconf `Camera.Menu.ApkGetVol` in cardv's settings
//!   store) is read before each alert. `OFF`, or a store that cannot be read: nothing is
//!   played (the screen still shows the alert). Otherwise the alert plays at the lower of
//!   `speedcam_volume` and the stock level, by scaling the samples down from the stock level
//!   ([`scaled`]): cardv plays at its own level and its `AoVol` is never touched (each `AoVol`
//!   makes cardv queue its own volume sound, and putting `OFF` back logs "volume off").
//! - recorderd: the same rule, applied by recorderd, which owns the speaker volume setting;
//!   it answers `speaker_off` when it is off.
//!
//! **Speaker off, alerts on** ([`Level::EvenWhenOff`], the user's
//! `speedcam_speak_when_speaker_off`, default off): with the speaker off the alert is still
//! played, at [`SPEAKER_OFF_VOLUME`] (the stock "Low") or `speedcam_volume` if lower; with the
//! speaker on nothing changes. cardv: the lab's `AoVol` path below, at that level, OFF back
//! after the sound; a store that cannot be read stays silent (OFF could not be put back).
//! recorderd: the usual request first; only on `speaker_off` it is sent again at that level
//! with `force` (recorderd then plays it at `volume`).
//!
//! The WAV is a file in tmpfs (a ring of [`RING`] names) that is deleted
//! [`RESTORE_AFTER_S`] after the sound's estimated end ([`Player::tick`]; tmpfs is small).
//!
//! **Lab** ([`Level::LabMin`], `speedcamd run --sim-track … --volume-min` only): the lowest
//! non-zero level (setting 1, cardv −33 dB), played even when the user's speaker is off, for a
//! bench test next to someone asleep. Never in a service. With the stock speaker on it is
//! scaled like any alert. With it off (or unknown) cardv would play nothing, so only here (and
//! for [`Level::EvenWhenOff`] with the speaker off) is `AoVol` sent: alone, then speedcamd
//! waits until cardv has read it from the FIFO ([`wait_read`]) before the `audioplay`, and the
//! stock level (read again then) is put back [`RESTORE_AFTER_S`] after the sound.

use std::fs::OpenOptions;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::speech;

/// Files in the ring.
pub const RING: usize = 4;
/// The ring file is deleted (and, lab only, the stock volume put back) this long after an
/// announcement's estimated end (seconds): cardv may start it late, and a change while it
/// plays could cut its tail.
pub const RESTORE_AFTER_S: f64 = 1.5;
/// Lab `AoVol`: how long to wait for cardv to read it before giving up (no `audioplay` then).
pub const AOVOL_READ_TIMEOUT: Duration = Duration::from_secs(1);
/// Lab `AoVol`: after cardv has read it, time for it to set the volume before the `audioplay`.
pub const AOVOL_SETTLE: Duration = Duration::from_millis(50);
/// Lab `AoVol`: never less than this between it and the `audioplay`, whatever `FIONREAD` says.
pub const AOVOL_MIN_GAP: Duration = Duration::from_millis(200);
/// cardv's settings store in RAM (Phase 1; CONTRACTS "Stock recorder status").
pub const STOCK_STORE: &str = "/tmp/cgi_config.bin";
/// recorderd's audio socket (speedcam/README.md "recorderd audio socket").
pub const RECORDERD_AUDIO: &str = "/tmp/recorderd-audio.sock";
/// Largest WAV sent to recorderd (16 s at 16 kHz mono 16-bit, plus the header).
pub const MAX_WAV_BYTES: usize = 512 << 10;
/// cardv's "volume off".
pub const DB_OFF: i32 = -100;
/// The lowest non-zero alert level (the `speedcam_volume` scale).
pub const LAB_MIN_VOLUME: u8 = 1;
/// The level of an alert played with the speaker off ([`Level::EvenWhenOff`]): the stock "Low".
pub use dtt_core::speedcams::SPEAKER_OFF_VOLUME;

/// The stock *Speaker volume* in cardv's dB, from its settings store: the stock web CGI's
/// `setAoVol` mapping, `OFF` → -100 (cardv plays nothing), `VOL4` → -20, `VOL7` → -10,
/// `VOL10` → 0.
pub fn stock_db(store: &[u8]) -> Option<i32> {
    let key = b"Camera.Menu.ApkGetVol=";
    let at = store.windows(key.len()).position(|w| w == key)? + key.len();
    let rest = &store[at..];
    let end = rest
        .iter()
        .position(|&b| b == b';' || b == b'\n' || b == 0)?;
    match &rest[..end] {
        b"OFF" => Some(DB_OFF),
        b"VOL4" => Some(-20),
        b"VOL7" => Some(-10),
        b"VOL10" => Some(0),
        _ => None,
    }
}

/// cardv's volume in dB for a 1–100 setting: 100 → 0 dB, 70 → -10, 40 → -20 (the stock
/// app's High/Medium/Low), 10 → -30, 1 → -33. 0 is not played at all.
pub fn volume_db(v: u8) -> i32 {
    ((v.min(100) as f64 - 100.0) / 3.0).round() as i32
}

/// `samples` `db` decibels quieter (0 or more: unchanged).
pub fn scaled(samples: &[i16], db: i32) -> Vec<i16> {
    if db >= 0 {
        return samples.to_vec();
    }
    let g = 10f64.powf(f64::from(db) / 20.0);
    samples
        .iter()
        .map(|&s| (f64::from(s) * g).round() as i16)
        .collect()
}

/// Our ring file names only: `<dir>/say-<n>.wav`, plain ASCII, absolute, no spaces.
pub fn safe_path(dir: &Path, p: &Path) -> bool {
    let Some(s) = p.to_str() else { return false };
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    p.is_absolute()
        && p.parent() == Some(dir)
        && s.len() < 200
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b))
        && name.len() == "say-0.wav".len()
        && name.starts_with("say-")
        && name.ends_with(".wav")
        && name.as_bytes()[4].is_ascii_digit()
        && !s.contains("Power_O")
        && !s.contains("Factory_reset")
        && !s.contains("AOOpen")
        && !s.contains("AOClose")
}

/// Where the sound goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// cardv's control FIFO, WAVs in a ring under `ring`, the stock volume from `stock_store`
    /// (`None`: unknown, so nothing is played except in the lab).
    Cardv {
        fifo: PathBuf,
        ring: PathBuf,
        stock_store: Option<PathBuf>,
    },
    /// recorderd's audio socket.
    Recorderd { socket: PathBuf },
}

impl Output {
    pub fn name(&self) -> &'static str {
        match self {
            Output::Cardv { .. } => "cardv",
            Output::Recorderd { .. } => "recorderd",
        }
    }
}

/// How loud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// `speedcam_volume` (0–100), capped by the user's speaker volume, nothing when it is off.
    Setting(u8),
    /// `speedcam_speak_when_speaker_off` on: as [`Level::Setting`] with the speaker on; with it
    /// off, the lower of `speedcam_volume` and [`SPEAKER_OFF_VOLUME`]. 0: nothing.
    EvenWhenOff(u8),
    /// Lab only: [`LAB_MIN_VOLUME`], also when the speaker is off.
    LabMin,
}

impl Level {
    /// `speedcam_volume` 0: screen only, nothing is played.
    pub fn is_zero(self) -> bool {
        matches!(self, Level::Setting(0) | Level::EvenWhenOff(0))
    }
}

/// cardv: the level to play at (dB) and the `AoVol` it needs (only with the speaker off),
/// given the stock speaker level (`None`: unknown). `Err`: silent on purpose.
pub fn cardv_level(level: Level, stock: Option<i32>) -> Result<(i32, Option<i32>), Silence> {
    match (level, stock) {
        (Level::Setting(0) | Level::EvenWhenOff(0), _) => Err(Silence::VolumeZero),
        (Level::LabMin, Some(s)) if s != DB_OFF => Ok((volume_db(LAB_MIN_VOLUME).min(s), None)),
        (Level::LabMin, _) => {
            let db = volume_db(LAB_MIN_VOLUME);
            Ok((db, Some(db)))
        }
        // Unknown: OFF could not be put back after an AoVol, so nothing is played.
        (Level::Setting(_) | Level::EvenWhenOff(_), None) => Err(Silence::SpeakerUnknown),
        (Level::Setting(_), Some(DB_OFF)) => Err(Silence::SpeakerOff),
        (Level::EvenWhenOff(v), Some(DB_OFF)) => {
            let db = volume_db(v.min(SPEAKER_OFF_VOLUME));
            Ok((db, Some(db)))
        }
        (Level::Setting(v) | Level::EvenWhenOff(v), Some(s)) => Ok((volume_db(v).min(s), None)),
    }
}

/// recorderd: the request's `volume` and `force`, and, on `speaker_off`, the retry (`None`: no
/// retry, silent).
pub fn recorderd_level(level: Level) -> ((u8, bool), Option<(u8, bool)>) {
    match level {
        Level::Setting(v) => ((v.min(100), false), None),
        Level::EvenWhenOff(v) => ((v.min(100), false), Some((v.min(SPEAKER_OFF_VOLUME), true))),
        Level::LabMin => ((LAB_MIN_VOLUME, true), None),
    }
}

/// What became of one announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Handed to the recorder; `volume` as played (dB for cardv, 1–100 for recorderd).
    Played { volume: i32 },
    /// Not played on purpose: `speedcam_volume` 0, the speaker is off, or its level is unknown.
    Silent(Silence),
    /// The recorder could not take it (not running, no audio socket yet, an error).
    Failed,
}

/// Why nothing was played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silence {
    /// `speedcam_volume` is 0.
    VolumeZero,
    /// The user's speaker volume is off.
    SpeakerOff,
    /// The stock speaker volume could not be read (cardv's settings store).
    SpeakerUnknown,
}

impl Silence {
    pub fn name(self) -> &'static str {
        match self {
            Silence::VolumeZero => "speedcam_volume 0",
            Silence::SpeakerOff => "speaker off",
            Silence::SpeakerUnknown => "speaker volume unknown",
        }
    }
}

/// cardv's level to put back after an `AoVol`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Restore {
    /// The stock level when the `AoVol` was sent (used if the store cannot be read then).
    stock: i32,
    /// Monotonic time to put it back.
    at: f64,
    /// The `AoVol` cardv is at meanwhile.
    set: i32,
}

/// The player.
#[derive(Debug)]
pub struct Player {
    out: Output,
    next: usize,
    /// Monotonic time the current sound ends (estimate).
    pub busy_until: f64,
    /// The last failure was logged (until something plays again).
    failed_logged: bool,
    /// The last silence reason logged (until it changes).
    silence_logged: Option<Silence>,
    /// cardv, after an `AoVol` (speaker off): the stock volume to put back, when, and the level
    /// cardv is at until then.
    restore: Option<Restore>,
    /// cardv: ring files to delete, and when.
    delete: Vec<(PathBuf, f64)>,
}

impl Player {
    pub fn new(out: Output) -> Player {
        Player {
            out,
            next: 0,
            busy_until: 0.0,
            failed_logged: false,
            silence_logged: None,
            restore: None,
            delete: Vec::new(),
        }
    }

    pub fn output(&self) -> &Output {
        &self.out
    }

    /// Deletes played ring files and (after an `AoVol`) puts the stock volume back once the
    /// last announcement is over (call every loop).
    pub fn tick(&mut self, now: f64) {
        if let Some(r) = self.restore
            && now >= r.at
        {
            self.restore = None;
            if let Output::Cardv {
                fifo, stock_store, ..
            } = &self.out
            {
                // The stock level now (the user may have changed it meanwhile), else as it was.
                let db = stock_store
                    .as_deref()
                    .and_then(|p| std::fs::read(p).ok())
                    .and_then(|b| stock_db(&b))
                    .unwrap_or(r.stock);
                let _ = send(fifo, &format!("AoVol {db}"));
            }
        }
        self.delete.retain(|(p, at)| {
            if now < *at {
                return true;
            }
            let _ = std::fs::remove_file(p);
            false
        });
    }

    /// When [`Player::tick`] has something to do (monotonic seconds).
    pub fn next_tick(&self) -> Option<f64> {
        let del = self.delete.iter().map(|d| d.1);
        self.restore
            .map(|r| r.at)
            .into_iter()
            .chain(del)
            .reduce(f64::min)
    }

    /// At exit: the stock volume back and the ring files gone at once.
    ///
    /// (A stopped speedcamd with an `AoVol` pending puts the stock level back here; a killed one
    /// leaves cardv at the alert level until the next stock volume change or reboot.)
    pub fn finish(&mut self) {
        self.tick(f64::INFINITY);
    }

    /// Seconds of sound still playing at `now`.
    pub fn busy_s(&self, now: f64) -> f64 {
        (self.busy_until - now).max(0.0)
    }

    /// Plays `samples` at `level`.
    pub fn play(&mut self, samples: &[i16], level: Level, now: f64) -> Outcome {
        if samples.is_empty() {
            return Outcome::Failed;
        }
        if level.is_zero() {
            return self.silent(Silence::VolumeZero);
        }
        let res = match self.out.clone() {
            Output::Cardv {
                fifo,
                ring,
                stock_store,
            } => self.play_cardv(&fifo, &ring, stock_store.as_deref(), samples, level, now),
            Output::Recorderd { socket } => play_recorderd(&socket, samples, level),
        };
        match res {
            Ok(Ok(volume)) => {
                self.failed_logged = false;
                self.silence_logged = None;
                self.busy_until = self.busy_until.max(now)
                    + speech::seconds(samples)
                    + crate::engine::AUDIO_LATENCY_S;
                let after = self.busy_until + RESTORE_AFTER_S;
                if let Some(r) = &mut self.restore {
                    r.at = after;
                }
                Outcome::Played { volume }
            }
            Ok(Err(why)) => self.silent(why),
            Err(e) => {
                if !self.failed_logged {
                    eprintln!(
                        "speedcamd: cannot play through {}: {e}; alerts on the screen only",
                        self.out.name()
                    );
                    self.failed_logged = true;
                }
                Outcome::Failed
            }
        }
    }

    fn silent(&mut self, why: Silence) -> Outcome {
        if self.silence_logged != Some(why) {
            eprintln!(
                "speedcamd: {}: alerts on the screen only, no sound",
                why.name()
            );
            self.silence_logged = Some(why);
        }
        Outcome::Silent(why)
    }

    /// cardv: the samples scaled to the alert level, the ring file, one `audioplay`. Speaker
    /// off (lab, or [`Level::EvenWhenOff`]): `AoVol` first, read by cardv before the
    /// `audioplay`. `Ok(Err(_))`: silent on purpose.
    fn play_cardv(
        &mut self,
        fifo: &Path,
        ring: &Path,
        store: Option<&Path>,
        samples: &[i16],
        level: Level,
        now: f64,
    ) -> io::Result<Result<i32, Silence>> {
        let stock = store.and_then(|p| std::fs::read(p).ok().and_then(|b| stock_db(&b)));
        // The level to play at, and the AoVol it needs (speaker off only).
        let (db, aovol) = match cardv_level(level, stock) {
            Ok(l) => l,
            Err(why) => return Ok(Err(why)),
        };
        // cardv plays at its current level: the stock one, or the AoVol.
        let at = aovol.or(stock).unwrap_or(db);
        std::fs::create_dir_all(ring)?;
        let path = ring.join(format!("say-{}.wav", self.next % RING));
        if !safe_path(ring, &path) {
            return Err(io::Error::other(format!("refused path {}", path.display())));
        }
        // A ring name is only reused RING announcements later (its file long gone, or about to
        // be: it is rewritten now and deleted after this sound instead).
        self.delete.retain(|(p, _)| *p != path);
        std::fs::write(&path, speech::wav(&scaled(samples, db - at)))?;
        // Deleted after the sound (the same estimate as `play`'s).
        let end =
            self.busy_until.max(now) + speech::seconds(samples) + crate::engine::AUDIO_LATENCY_S;
        self.delete.push((path.clone(), end + RESTORE_AFTER_S));
        // Not again while cardv is still at this AoVol from the last alert.
        if let Some(v) = aovol
            && self.restore.is_none_or(|r| r.set != v)
        {
            let sent = send(fifo, &format!("AoVol {v}")).and_then(|f| wait_read(&f));
            if let Err(e) = sent {
                self.delete.pop();
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        }
        if let Err(e) = send(fifo, &format!("audioplay 1 {}", path.display())) {
            self.delete.pop();
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        self.next += 1;
        if let Some(v) = aovol {
            // The stock level back after the sound; unknown (lab only): left at the lab level.
            self.restore = stock.map(|s| Restore {
                stock: s,
                at: now,
                set: v,
            });
        }
        Ok(Ok(db))
    }
}

/// One line to cardv's FIFO: non-blocking open (ENXIO without a reader), one `write()` of the
/// whole line, less than PIPE_BUF (atomic next to other writers: camweb, stockbridge). The open
/// FIFO is returned for [`wait_read`].
fn send(fifo: &Path, line: &str) -> io::Result<std::fs::File> {
    let mut f = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_APPEND)
        .open(fifo)?;
    write_line(&mut f, line)?;
    Ok(f)
}

/// `line` and its newline in exactly one `write()`; a short write is an error.
fn write_line<W: io::Write>(w: &mut W, line: &str) -> io::Result<()> {
    if line.contains('\n') || line.len() >= 512 {
        return Err(io::Error::other("not one short line"));
    }
    let buf = format!("{line}\n");
    #[cfg(test)]
    tests::WRITES.with(|v| v.borrow_mut().push(buf.clone()));
    let n = w.write(buf.as_bytes())?;
    if n != buf.len() {
        return Err(io::Error::other(format!(
            "short write {n} of {}",
            buf.len()
        )));
    }
    Ok(())
}

/// Waits until the FIFO holds nothing unread (`FIONREAD` 0; Linux counts a pipe's unread bytes
/// on either end), so cardv has taken what was just written in a read of its own, then
/// [`AOVOL_SETTLE`], and at least [`AOVOL_MIN_GAP`] in all. Gives up after
/// [`AOVOL_READ_TIMEOUT`].
fn wait_read(f: &std::fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let t = std::time::Instant::now();
    loop {
        let mut n: libc::c_int = 0;
        if unsafe { libc::ioctl(f.as_raw_fd(), libc::FIONREAD, &mut n) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            std::thread::sleep(AOVOL_SETTLE.max(AOVOL_MIN_GAP.saturating_sub(t.elapsed())));
            return Ok(());
        }
        if t.elapsed() >= AOVOL_READ_TIMEOUT {
            return Err(io::Error::other("cardv did not read the AoVol"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// recorderd: one request per connection, 2 s at most. `Ok(Err(_))`: silent on purpose.
fn play_recorderd(
    socket: &Path,
    samples: &[i16],
    level: Level,
) -> io::Result<Result<i32, Silence>> {
    let wav = speech::wav(samples);
    if wav.len() > MAX_WAV_BYTES {
        return Err(io::Error::other("sentence too long for recorderd"));
    }
    let (first, retry) = recorderd_level(level);
    match (request_recorderd(socket, &wav, first)?, retry) {
        (Err(Silence::SpeakerOff), Some(r)) => request_recorderd(socket, &wav, r),
        (res, _) => Ok(res),
    }
}

/// One `play` request (`volume`, `force`) on its own connection.
fn request_recorderd(
    socket: &Path,
    wav: &[u8],
    (volume, force): (u8, bool),
) -> io::Result<Result<i32, Silence>> {
    let mut req = serde_json::json!({"op": "play", "volume": volume, "bytes": wav.len()});
    if force {
        req["force"] = true.into();
    }
    let mut s = UnixStream::connect(socket)?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut msg = req.to_string().into_bytes();
    msg.push(b'\n');
    msg.extend_from_slice(wav);
    s.write_all(&msg)?;
    let mut line = String::new();
    // A reply is one short line.
    io::BufReader::new(io::Read::take(s, 1024)).read_line(&mut line)?;
    let v: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|_| io::Error::other(format!("bad reply {:?}", line.trim())))?;
    if v["ok"] == true {
        let applied = v["volume"].as_i64().unwrap_or(i64::from(volume)) as i32;
        return Ok(Ok(applied));
    }
    match v["error"].as_str() {
        Some("speaker_off") => Ok(Err(Silence::SpeakerOff)),
        Some(code) => Err(io::Error::other(format!(
            "recorderd: {code} ({})",
            v["message"].as_str().unwrap_or("")
        ))),
        None => Err(io::Error::other(format!("bad reply {:?}", line.trim()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;
    use std::os::unix::net::UnixListener;

    thread_local! {
        /// Every line [`write_line`] wrote on this thread.
        pub(super) static WRITES: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("speedcam-player-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cardv(d: &Path, store: Option<&[u8]>) -> (Player, PathBuf, PathBuf) {
        let fifo = d.join("fifo");
        std::fs::write(&fifo, b"").unwrap();
        let ring = d.join("ring");
        let st = d.join("cgi_config.bin");
        if let Some(b) = store {
            std::fs::write(&st, b).unwrap();
        }
        let p = Player::new(Output::Cardv {
            fifo: fifo.clone(),
            ring: ring.clone(),
            stock_store: Some(st),
        });
        (p, fifo, ring)
    }

    #[test]
    fn volumes() {
        assert_eq!(volume_db(100), 0);
        assert_eq!(volume_db(70), -10);
        assert_eq!(volume_db(40), -20);
        assert_eq!(volume_db(10), -30);
        assert_eq!(volume_db(1), -33);
        assert_eq!(volume_db(255), 0);
    }

    #[test]
    fn only_ring_names_pass() {
        let d = Path::new("/tmp/dtt-speedcam");
        assert!(safe_path(d, &d.join("say-0.wav")));
        assert!(safe_path(d, &d.join("say-3.wav")));
        for bad in [
            "/customer/audio/Power_Off.wav",
            "/tmp/dtt-speedcam/Power_Off.wav",
            "/tmp/dtt-speedcam/Factory_reset_Please_restart_device.wav",
            "/tmp/dtt-speedcam/AOClose",
            "/tmp/dtt-speedcam/say-0.wav\nrec 0",
            "/tmp/dtt-speedcam/say 0.wav",
            "/tmp/other/say-0.wav",
            "say-0.wav",
            "/tmp/dtt-speedcam/say-10.wav",
        ] {
            assert!(!safe_path(d, Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn stock_store_values() {
        assert_eq!(
            stock_db(b"\x01\x00Camera.Menu.ApkGetMic=ON;;\nCamera.Menu.ApkGetVol=OFF;;\n"),
            Some(-100)
        );
        assert_eq!(stock_db(b"Camera.Menu.ApkGetVol=VOL7;;"), Some(-10));
        assert_eq!(stock_db(b"Camera.Menu.ApkGetVol=VOL99;;"), None);
        assert_eq!(stock_db(b"nothing"), None);
    }

    /// Every write() to cardv's FIFO this thread made (tests only).
    pub(super) fn writes() -> Vec<String> {
        WRITES.with(|v| v.borrow().clone())
    }

    /// The WAV's samples.
    fn pcm(path: &Path) -> Vec<i16> {
        let b = std::fs::read(path).unwrap();
        b[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect()
    }

    #[test]
    fn scaling() {
        assert_eq!(scaled(&[1000, -1000, 7], 0), vec![1000, -1000, 7]);
        assert_eq!(scaled(&[1000, -1000, 7], 5), vec![1000, -1000, 7]);
        assert_eq!(scaled(&[1000, -1000], -20), vec![100, -100]);
        assert_eq!(scaled(&[30_000], -10), vec![9487]);
    }

    /// Never louder than the stock volume, and cardv's AoVol is never touched: quieter alerts
    /// are scaled down from the stock level. Each write() is one whole line.
    #[test]
    fn never_louder_than_the_stock_volume_and_no_aovol() {
        let d = tmp("cap");
        let (mut p, fifo, ring) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=VOL7;;\n"));
        let s = vec![10_000i16; 16_000];
        assert_eq!(
            p.play(&s, Level::Setting(100), 10.0),
            Outcome::Played { volume: -10 }
        );
        assert!((p.busy_s(10.0) - 1.4).abs() < 1e-9);
        assert_eq!(pcm(&ring.join("say-0.wav"))[0], 10_000);
        assert_eq!(
            p.play(&s, Level::Setting(70), 20.0),
            Outcome::Played { volume: -10 }
        );
        assert_eq!(
            p.play(&s, Level::Setting(40), 30.0),
            Outcome::Played { volume: -20 }
        );
        // -20 dB on a -10 dB speaker: the samples 10 dB down.
        assert_eq!(pcm(&ring.join("say-2.wav"))[0], 3162);
        assert_eq!(
            std::fs::read(ring.join("say-1.wav")).unwrap().len(),
            44 + 32_000
        );
        let r = ring.display();
        let want = format!(
            "audioplay 1 {r}/say-0.wav\naudioplay 1 {r}/say-1.wav\naudioplay 1 {r}/say-2.wav\n"
        );
        assert_eq!(std::fs::read_to_string(&fifo).unwrap(), want);
        let w = writes();
        assert_eq!(w.len(), 3, "{w:?}");
        for line in &w {
            assert!(
                line.starts_with("audioplay 1 ") && line.ends_with('\n'),
                "{line:?}"
            );
            assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        }
        // Each file is deleted 1.5 s after its sound: 30 + 1 s + 0.4 s latency + 1.5 s.
        assert_eq!(p.next_tick(), Some(12.9));
        p.tick(25.0);
        assert!(!ring.join("say-0.wav").exists() && !ring.join("say-1.wav").exists());
        assert!(ring.join("say-2.wav").exists());
        assert_eq!(p.next_tick(), Some(32.9));
        p.tick(33.0);
        assert!(!ring.join("say-2.wav").exists());
        assert_eq!(p.next_tick(), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The ring rotates; back to back sounds queue; nothing is left at exit.
    #[test]
    fn ring_and_back_to_back_sounds() {
        let d = tmp("ring");
        let (mut p, fifo, ring) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=VOL10;;\n"));
        let s = vec![0i16; 16_000];
        for i in 0..5 {
            assert!(matches!(
                p.play(&s, Level::Setting(70), 10.0 + i as f64 * 0.1),
                Outcome::Played { volume: -10 }
            ));
        }
        // The fifth reused say-0 before the first was deleted: deleted once, after the fifth.
        assert_eq!(p.delete.len(), 4);
        p.finish();
        let r = ring.display();
        let mut want = String::new();
        for n in [0, 1, 2, 3, 0] {
            want += &format!("audioplay 1 {r}/say-{n}.wav\n");
        }
        assert_eq!(std::fs::read_to_string(&fifo).unwrap(), want);
        assert_eq!(std::fs::read_dir(&ring).unwrap().count(), 0);
        assert_eq!(writes().len(), 5);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// OFF or unknown: nothing sent; volume 0: nothing sent. The lab level plays anyway: with
    /// the speaker off by AoVol -33 (alone in its write, read by cardv before the audioplay)
    /// and OFF put back after; with the speaker on by scaling, no AoVol.
    #[test]
    fn off_is_never_overridden_except_in_the_lab() {
        let d = tmp("off");
        let (mut p, fifo, ring) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=OFF;;\n"));
        let s = vec![10_000i16; 16_000];
        assert_eq!(
            p.play(&s, Level::Setting(70), 1.0),
            Outcome::Silent(Silence::SpeakerOff)
        );
        assert_eq!(
            p.play(&s, Level::Setting(0), 2.0),
            Outcome::Silent(Silence::VolumeZero)
        );
        assert_eq!(std::fs::read_to_string(&fifo).unwrap(), "");
        assert_eq!(
            p.play(&s, Level::LabMin, 3.0),
            Outcome::Played { volume: -33 }
        );
        // Played at the AoVol: the samples as they are.
        assert_eq!(pcm(&ring.join("say-0.wav"))[0], 10_000);
        p.tick(10.0);
        let r = ring.display();
        assert_eq!(
            std::fs::read_to_string(&fifo).unwrap(),
            format!("AoVol -33\naudioplay 1 {r}/say-0.wav\nAoVol -100\n")
        );
        assert_eq!(
            writes(),
            [
                "AoVol -33\n",
                &format!("audioplay 1 {r}/say-0.wav\n"),
                "AoVol -100\n"
            ]
        );
        assert!(!ring.join("say-0.wav").exists());
        // No store: unknown, silent; the lab level still plays, and nothing is put back.
        let d2 = tmp("unknown");
        let (mut q, fifo2, _) = cardv(&d2, None);
        assert_eq!(
            q.play(&s, Level::Setting(70), 1.0),
            Outcome::Silent(Silence::SpeakerUnknown)
        );
        assert_eq!(
            q.play(&s, Level::LabMin, 2.0),
            Outcome::Played { volume: -33 }
        );
        assert_eq!(q.restore, None);
        assert!(
            std::fs::read_to_string(&fifo2)
                .unwrap()
                .starts_with("AoVol -33\naudioplay")
        );
        // Speaker on (VOL4, -20 dB): the lab level by scaling 13 dB down, no AoVol.
        let d3 = tmp("labon");
        let (mut r3, fifo3, ring3) = cardv(&d3, Some(b"Camera.Menu.ApkGetVol=VOL4;;\n"));
        assert_eq!(
            r3.play(&s, Level::LabMin, 1.0),
            Outcome::Played { volume: -33 }
        );
        assert_eq!(pcm(&ring3.join("say-0.wav"))[0], 2239);
        r3.finish();
        assert!(!std::fs::read_to_string(&fifo3).unwrap().contains("AoVol"));
        for d in [d, d2, d3] {
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    /// A line is one write() of the whole line; anything else is refused before writing.
    #[test]
    fn one_line_per_write() {
        struct Calls(Vec<Vec<u8>>, usize);
        impl io::Write for Calls {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.push(b.to_vec());
                Ok(b.len().min(self.1))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut c = Calls(Vec::new(), usize::MAX);
        write_line(&mut c, "audioplay 1 /tmp/dtt-speedcam/say-0.wav").unwrap();
        write_line(&mut c, "AoVol -33").unwrap();
        assert_eq!(
            c.0,
            [
                b"audioplay 1 /tmp/dtt-speedcam/say-0.wav\n".to_vec(),
                b"AoVol -33\n".to_vec()
            ]
        );
        assert!(write_line(&mut c, "AoVol -33\naudioplay 1 x").is_err());
        assert!(write_line(&mut c, &"x".repeat(600)).is_err());
        assert_eq!(c.0.len(), 2);
        // A short write is an error, never completed by a second write().
        let mut short = Calls(Vec::new(), 4);
        assert!(write_line(&mut short, "AoVol -33").is_err());
        assert_eq!(short.0.len(), 1);
    }

    /// The lab AoVol waits for cardv to read it: a real FIFO whose reader takes the line
    /// only after 300 ms gets the audioplay in a later read (Linux: `FIONREAD` on the write
    /// end; macOS reports 0 there).
    #[cfg(target_os = "linux")]
    #[test]
    fn lab_aovol_is_read_before_the_audioplay() {
        let d = tmp("wait");
        let fifo = d.join("cardv_fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let f2 = fifo.clone();
        let reader = std::thread::spawn(move || {
            let mut f = std::fs::File::open(&f2).unwrap();
            let mut reads = Vec::new();
            std::thread::sleep(Duration::from_millis(300));
            let mut buf = [0u8; 512];
            let t = std::time::Instant::now();
            while reads.len() < 2 && t.elapsed() < Duration::from_secs(5) {
                let n = f.read(&mut buf).unwrap();
                if n > 0 {
                    reads.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                }
            }
            reads
        });
        // Let the reader open its end first.
        std::thread::sleep(Duration::from_millis(100));
        let mut p = Player::new(Output::Cardv {
            fifo,
            ring: d.join("ring"),
            stock_store: None,
        });
        let t = std::time::Instant::now();
        assert_eq!(
            p.play(&[1, 2, 3], Level::LabMin, 0.0),
            Outcome::Played { volume: -33 }
        );
        assert!(t.elapsed() >= Duration::from_millis(300));
        let reads = reader.join().unwrap();
        assert_eq!(reads[0], "AoVol -33\n");
        assert!(reads[1].starts_with("audioplay 1 "), "{reads:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A real FIFO with no reader: the open fails at once (ENXIO) instead of blocking.
    #[test]
    fn fifo_without_reader_does_not_block() {
        let d = tmp("nr");
        let fifo = d.join("cardv_fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mut p = Player::new(Output::Cardv {
            fifo,
            ring: d.join("ring"),
            stock_store: None,
        });
        let t = std::time::Instant::now();
        assert_eq!(p.play(&[1, 2, 3], Level::LabMin, 0.0), Outcome::Failed);
        assert!(t.elapsed().as_millis() < 500);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A stand-in recorderd audio socket: the request line and the WAV, then `reply`.
    fn fake_recorderd(
        sock: &Path,
        replies: Vec<&'static str>,
    ) -> std::thread::JoinHandle<Vec<(serde_json::Value, Vec<u8>)>> {
        let l = UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            let mut got = Vec::new();
            for reply in replies {
                let (s, _) = l.accept().unwrap();
                let mut r = io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                let mut wav = vec![0u8; v["bytes"].as_u64().unwrap() as usize];
                r.read_exact(&mut wav).unwrap();
                (&s).write_all(reply.as_bytes()).unwrap();
                got.push((v, wav));
            }
            got
        })
    }

    #[test]
    fn recorderd_audio_socket() {
        let d = tmp("rec");
        let sock = d.join("a.sock");
        // No socket yet (G3 not done): failed, logged once, nothing blocks.
        let mut p = Player::new(Output::Recorderd {
            socket: sock.clone(),
        });
        let s = vec![7i16; 8_000];
        assert_eq!(p.play(&s, Level::Setting(70), 0.0), Outcome::Failed);
        let h = fake_recorderd(
            &sock,
            vec![
                "{\"ok\":true,\"duration_ms\":500,\"volume\":40}\n",
                "{\"ok\":false,\"error\":\"speaker_off\",\"message\":\"speaker is off\"}\n",
                "{\"ok\":true,\"duration_ms\":500,\"volume\":1}\n",
                "{\"ok\":false,\"error\":\"invalid_value\",\"message\":\"unknown op\"}\n",
            ],
        );
        assert_eq!(
            p.play(&s, Level::Setting(70), 1.0),
            Outcome::Played { volume: 40 }
        );
        assert!((p.busy_s(1.0) - 0.9).abs() < 1e-9);
        assert_eq!(
            p.play(&s, Level::Setting(70), 2.0),
            Outcome::Silent(Silence::SpeakerOff)
        );
        assert_eq!(
            p.play(&s, Level::LabMin, 3.0),
            Outcome::Played { volume: 1 }
        );
        assert_eq!(p.play(&s, Level::Setting(70), 4.0), Outcome::Failed);
        let got = h.join().unwrap();
        assert_eq!(
            got[0].0,
            serde_json::json!({"op": "play", "volume": 70, "bytes": 44 + 16_000})
        );
        assert_eq!(got[0].1, speech::wav(&s));
        assert_eq!(
            got[2].0,
            serde_json::json!({"op": "play", "volume": 1, "bytes": 44 + 16_000, "force": true})
        );
        // No ring files in recorderd boots, and no FIFO.
        assert!(!d.join("ring").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The level decision for cardv: `speedcam_speak_when_speaker_off` changes only the speaker
    /// OFF case (the Low level by AoVol, or `speedcam_volume` if lower); never louder than the
    /// speaker when it is on; unknown stays silent.
    #[test]
    fn cardv_level_decision() {
        let off = Some(DB_OFF);
        for v in [10, 40, 70, 100] {
            for s in [Some(-20), Some(-10), Some(0), off, None] {
                let normal = cardv_level(Level::Setting(v), s);
                let even = cardv_level(Level::EvenWhenOff(v), s);
                if s == off {
                    assert_eq!(normal, Err(Silence::SpeakerOff));
                    let db = volume_db(v.min(40));
                    assert_eq!(even, Ok((db, Some(db))), "v {v}");
                    assert!(db <= -20, "never above Low");
                } else {
                    // Speaker on (or unknown): exactly as without the setting.
                    assert_eq!(even, normal, "v {v}, stock {s:?}");
                }
            }
        }
        assert_eq!(
            cardv_level(Level::EvenWhenOff(70), off),
            Ok((-20, Some(-20)))
        );
        assert_eq!(
            cardv_level(Level::EvenWhenOff(100), off),
            Ok((-20, Some(-20)))
        );
        assert_eq!(
            cardv_level(Level::EvenWhenOff(10), off),
            Ok((-30, Some(-30)))
        );
        assert_eq!(
            cardv_level(Level::EvenWhenOff(70), Some(-10)),
            Ok((-10, None))
        );
        assert_eq!(
            cardv_level(Level::EvenWhenOff(100), Some(-20)),
            Ok((-20, None))
        );
        assert_eq!(
            cardv_level(Level::EvenWhenOff(70), None),
            Err(Silence::SpeakerUnknown)
        );
        assert_eq!(
            cardv_level(Level::EvenWhenOff(0), off),
            Err(Silence::VolumeZero)
        );
        assert_eq!(
            cardv_level(Level::Setting(0), Some(0)),
            Err(Silence::VolumeZero)
        );
        // The lab level is unchanged.
        assert_eq!(cardv_level(Level::LabMin, off), Ok((-33, Some(-33))));
        assert_eq!(cardv_level(Level::LabMin, None), Ok((-33, Some(-33))));
        assert_eq!(cardv_level(Level::LabMin, Some(-20)), Ok((-33, None)));
    }

    /// The level decision for recorderd: the usual request first; the retry with `force` only
    /// for the setting, at the Low level or `speedcam_volume` if lower.
    #[test]
    fn recorderd_level_decision() {
        assert_eq!(recorderd_level(Level::Setting(70)), ((70, false), None));
        assert_eq!(
            recorderd_level(Level::EvenWhenOff(70)),
            ((70, false), Some((40, true)))
        );
        assert_eq!(
            recorderd_level(Level::EvenWhenOff(100)),
            ((100, false), Some((40, true)))
        );
        assert_eq!(
            recorderd_level(Level::EvenWhenOff(10)),
            ((10, false), Some((10, true)))
        );
        assert_eq!(recorderd_level(Level::LabMin), ((1, true), None));
    }

    /// cardv, speaker OFF, the setting on: `AoVol -20` alone, the audioplay with the samples as
    /// they are, OFF back after the sound; a second alert before that sends no second AoVol.
    /// With the speaker on: scaled, no AoVol, as without the setting.
    #[test]
    fn cardv_speaks_at_low_with_the_speaker_off_when_asked() {
        let d = tmp("evenoff");
        let (mut p, fifo, ring) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=OFF;;\n"));
        let s = vec![10_000i16; 16_000];
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(70), 1.0),
            Outcome::Played { volume: -20 }
        );
        assert_eq!(pcm(&ring.join("say-0.wav"))[0], 10_000);
        // Back to back: cardv is still at -20, so only the audioplay.
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(70), 1.5),
            Outcome::Played { volume: -20 }
        );
        // OFF back 1.5 s after the second sound's end: 1 + 1.4 + 1.4 + 1.5.
        assert_eq!(p.restore.map(|r| r.at), Some(5.3));
        p.tick(5.0);
        assert!(
            !std::fs::read_to_string(&fifo)
                .unwrap()
                .contains("AoVol -100")
        );
        p.tick(5.3);
        let r = ring.display();
        assert_eq!(
            writes(),
            [
                "AoVol -20\n".to_string(),
                format!("audioplay 1 {r}/say-0.wav\n"),
                format!("audioplay 1 {r}/say-1.wav\n"),
                "AoVol -100\n".to_string(),
            ]
        );
        // speedcam_volume 10 with the speaker off: its own -30, not Low.
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(10), 20.0),
            Outcome::Played { volume: -30 }
        );
        assert_eq!(writes()[4], "AoVol -30\n");
        p.finish();
        assert_eq!(writes().last().unwrap(), "AoVol -100\n");
        // Without the setting the same speaker stays silent.
        assert_eq!(
            p.play(&s, Level::Setting(70), 30.0),
            Outcome::Silent(Silence::SpeakerOff)
        );
        assert_eq!(writes().len(), 7);

        // Speaker on (VOL7): exactly the normal rule, by scaling, no AoVol.
        let d2 = tmp("evenon");
        let (mut q, fifo2, ring2) = cardv(&d2, Some(b"Camera.Menu.ApkGetVol=VOL7;;\n"));
        assert_eq!(
            q.play(&s, Level::EvenWhenOff(100), 1.0),
            Outcome::Played { volume: -10 }
        );
        assert_eq!(
            q.play(&s, Level::EvenWhenOff(40), 2.0),
            Outcome::Played { volume: -20 }
        );
        assert_eq!(pcm(&ring2.join("say-1.wav"))[0], 3162);
        q.finish();
        assert!(!std::fs::read_to_string(&fifo2).unwrap().contains("AoVol"));
        assert_eq!(q.restore, None);

        // Unknown speaker: silent, nothing sent.
        let d3 = tmp("evenunknown");
        let (mut u, fifo3, _) = cardv(&d3, None);
        assert_eq!(
            u.play(&s, Level::EvenWhenOff(70), 1.0),
            Outcome::Silent(Silence::SpeakerUnknown)
        );
        assert_eq!(std::fs::read_to_string(&fifo3).unwrap(), "");
        for d in [d, d2, d3] {
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    /// The level put back after an AoVol is the stock one at that time: a speaker turned on
    /// meanwhile is not turned off again.
    #[test]
    fn cardv_puts_back_the_current_stock_level() {
        let d = tmp("restore");
        let (mut p, fifo, _) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=OFF;;\n"));
        let s = vec![1i16; 16_000];
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(70), 1.0),
            Outcome::Played { volume: -20 }
        );
        std::fs::write(d.join("cgi_config.bin"), b"Camera.Menu.ApkGetVol=VOL10;;\n").unwrap();
        p.tick(10.0);
        assert!(
            std::fs::read_to_string(&fifo)
                .unwrap()
                .ends_with("AoVol 0\n")
        );
        // Store gone by then: the level it had.
        let (mut q, fifo2, _) = cardv(&tmp("restore2"), Some(b"Camera.Menu.ApkGetVol=OFF;;\n"));
        assert!(matches!(
            q.play(&s, Level::EvenWhenOff(70), 1.0),
            Outcome::Played { .. }
        ));
        std::fs::remove_file(fifo2.with_file_name("cgi_config.bin")).unwrap();
        q.tick(10.0);
        assert!(
            std::fs::read_to_string(&fifo2)
                .unwrap()
                .ends_with("AoVol -100\n")
        );
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_dir_all(fifo2.parent().unwrap()).unwrap();
    }

    /// recorderd, the setting on: speaker on, one request as usual; `speaker_off`, the same WAV
    /// again at the Low level (or lower) with `force`. Without the setting, no retry.
    #[test]
    fn recorderd_speaks_at_low_with_the_speaker_off_when_asked() {
        let d = tmp("recoff");
        let sock = d.join("a.sock");
        let mut p = Player::new(Output::Recorderd {
            socket: sock.clone(),
        });
        let h = fake_recorderd(
            &sock,
            vec![
                // Speaker at 70: played at the lower of the two, one request.
                "{\"ok\":true,\"duration_ms\":500,\"volume\":70}\n",
                // Speaker off: refused, then forced at 40.
                "{\"ok\":false,\"error\":\"speaker_off\",\"message\":\"speaker volume is off\"}\n",
                "{\"ok\":true,\"duration_ms\":500,\"volume\":40}\n",
                // speedcam_volume 10: forced at 10.
                "{\"ok\":false,\"error\":\"speaker_off\",\"message\":\"speaker volume is off\"}\n",
                "{\"ok\":true,\"duration_ms\":500,\"volume\":10}\n",
                // Without the setting: refused, no retry.
                "{\"ok\":false,\"error\":\"speaker_off\",\"message\":\"speaker volume is off\"}\n",
            ],
        );
        let s = vec![7i16; 8_000];
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(100), 1.0),
            Outcome::Played { volume: 70 }
        );
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(70), 5.0),
            Outcome::Played { volume: 40 }
        );
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(10), 10.0),
            Outcome::Played { volume: 10 }
        );
        assert_eq!(
            p.play(&s, Level::Setting(70), 15.0),
            Outcome::Silent(Silence::SpeakerOff)
        );
        // Volume 0: nothing is sent at all.
        assert_eq!(
            p.play(&s, Level::EvenWhenOff(0), 20.0),
            Outcome::Silent(Silence::VolumeZero)
        );
        let got = h.join().unwrap();
        let bytes = 44 + 16_000;
        let reqs: Vec<_> = got.iter().map(|g| g.0.clone()).collect();
        assert_eq!(
            reqs,
            [
                serde_json::json!({"op": "play", "volume": 100, "bytes": bytes}),
                serde_json::json!({"op": "play", "volume": 70, "bytes": bytes}),
                serde_json::json!({"op": "play", "volume": 40, "bytes": bytes, "force": true}),
                serde_json::json!({"op": "play", "volume": 10, "bytes": bytes}),
                serde_json::json!({"op": "play", "volume": 10, "bytes": bytes, "force": true}),
                serde_json::json!({"op": "play", "volume": 70, "bytes": bytes}),
            ]
        );
        // The retry carries the same WAV.
        assert_eq!(got[2].1, speech::wav(&s));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
