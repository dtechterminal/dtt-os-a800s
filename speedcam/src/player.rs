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
//! **Volume** (default pending owner, speedcam/README.md "Defaults"): the alert is never
//! louder than the user's speaker volume and never plays when it is off.
//! - cardv: the stock *Speaker volume* (nvconf `Camera.Menu.ApkGetVol` in cardv's settings
//!   store) is read before each alert. `OFF`, or a store that cannot be read: nothing is
//!   played (the screen still shows the alert). Otherwise the alert plays at the lower of
//!   `speedcam_volume` and the stock level. Only when that is below the stock level is
//!   `AoVol` sent (it is global), and the stock level is put back [`RESTORE_AFTER_S`] after
//!   the sound ([`Player::tick`]).
//! - recorderd: the same rule, applied by recorderd, which owns the speaker volume setting;
//!   it answers `speaker_off` when it is off.
//!
//! **Lab** ([`Level::LabMin`], `speedcamd run --sim-track … --volume-min` only): the lowest
//! non-zero level (setting 1, cardv −33 dB), played even when the user's speaker is off, for a
//! bench test next to someone asleep. Never in a service.

use std::fs::OpenOptions;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::speech;

/// Files in the ring.
pub const RING: usize = 4;
/// The stock volume is put back this long after an announcement's estimated end (seconds):
/// cardv may start it late, and a change while it plays could cut its tail.
pub const RESTORE_AFTER_S: f64 = 1.5;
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
    /// Lab only: [`LAB_MIN_VOLUME`], also when the speaker is off.
    LabMin,
}

/// What became of one announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Handed to the recorder; `volume` as sent (`AoVol` dB for cardv, 1–100 for recorderd).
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
    /// cardv: the stock volume to put back, and when.
    restore: Option<(i32, f64)>,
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
        }
    }

    pub fn output(&self) -> &Output {
        &self.out
    }

    /// Puts the stock volume back once the last announcement is over (call every loop).
    pub fn tick(&mut self, now: f64) {
        if let Some((db, at)) = self.restore
            && now >= at
        {
            self.restore = None;
            if let Output::Cardv { fifo, .. } = &self.out {
                let _ = send(fifo, &format!("AoVol {db}"));
            }
        }
    }

    /// When [`Player::tick`] has something to do (monotonic seconds).
    pub fn next_tick(&self) -> Option<f64> {
        self.restore.map(|r| r.1)
    }

    /// At exit: the stock volume back at once if it is still pending.
    pub fn finish(&mut self) {
        if let Some((_, at)) = self.restore {
            self.tick(at);
        }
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
        if level == Level::Setting(0) {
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
                if let Some((db, _)) = self.restore {
                    self.restore = Some((db, self.busy_until + RESTORE_AFTER_S));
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

    /// cardv: the level, then the ring file and `audioplay`. `Ok(Err(_))`: silent on purpose.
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
        let db = match (level, stock) {
            (Level::LabMin, _) => volume_db(LAB_MIN_VOLUME),
            (Level::Setting(_), None) => return Ok(Err(Silence::SpeakerUnknown)),
            (Level::Setting(_), Some(DB_OFF)) => return Ok(Err(Silence::SpeakerOff)),
            (Level::Setting(v), Some(s)) => volume_db(v).min(s),
        };
        std::fs::create_dir_all(ring)?;
        let path = ring.join(format!("say-{}.wav", self.next % RING));
        if !safe_path(ring, &path) {
            return Err(io::Error::other(format!("refused path {}", path.display())));
        }
        // Written in place: a ring file is only reused RING announcements later.
        std::fs::write(&path, speech::wav(samples))?;
        // cardv plays at the stock level between alerts (put back after each): AoVol only
        // when this one differs, and then the stock level is put back after it.
        let pending = self.restore.is_some();
        if Some(db) != stock || pending {
            send(fifo, &format!("AoVol {db}"))?;
        }
        send(fifo, &format!("audioplay 1 {}", path.display()))?;
        self.next += 1;
        self.restore = match stock {
            Some(s) if s != db => Some((s, now)),
            _ => None,
        };
        Ok(Ok(db))
    }
}

/// One line to cardv's FIFO: non-blocking open (ENXIO without a reader), one write of less
/// than PIPE_BUF (atomic next to other writers: camweb, stockbridge).
fn send(fifo: &Path, line: &str) -> io::Result<()> {
    debug_assert!(!line.contains('\n'));
    let mut f = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_APPEND)
        .open(fifo)?;
    f.write_all(format!("{line}\n").as_bytes())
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
    let (volume, force) = match level {
        Level::Setting(v) => (v.min(100), false),
        Level::LabMin => (LAB_MIN_VOLUME, true),
    };
    let mut req = serde_json::json!({"op": "play", "volume": volume, "bytes": wav.len()});
    if force {
        req["force"] = true.into();
    }
    let mut s = UnixStream::connect(socket)?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut msg = req.to_string().into_bytes();
    msg.push(b'\n');
    msg.extend_from_slice(&wav);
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

    /// At the stock level or louder: played at the stock level, no AoVol, nothing to put
    /// back. Quieter: AoVol, then the stock level back after the sound.
    #[test]
    fn never_louder_than_the_stock_volume() {
        let d = tmp("cap");
        let (mut p, fifo, ring) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=VOL7;;\n"));
        let s = vec![100i16; 16_000];
        assert_eq!(
            p.play(&s, Level::Setting(100), 10.0),
            Outcome::Played { volume: -10 }
        );
        assert!((p.busy_s(10.0) - 1.4).abs() < 1e-9);
        assert_eq!(p.next_tick(), None);
        assert_eq!(
            p.play(&s, Level::Setting(70), 20.0),
            Outcome::Played { volume: -10 }
        );
        assert_eq!(
            p.play(&s, Level::Setting(40), 30.0),
            Outcome::Played { volume: -20 }
        );
        // 30 + 1 s + 0.4 s latency + 1.5 s.
        assert_eq!(p.next_tick(), Some(32.9));
        p.tick(32.0);
        p.tick(33.0);
        assert_eq!(p.next_tick(), None);
        let r = ring.display();
        assert_eq!(
            std::fs::read_to_string(&fifo).unwrap(),
            format!(
                "audioplay 1 {r}/say-0.wav\naudioplay 1 {r}/say-1.wav\n\
                 AoVol -20\naudioplay 1 {r}/say-2.wav\nAoVol -10\n"
            )
        );
        assert_eq!(
            std::fs::read(ring.join("say-1.wav")).unwrap().len(),
            44 + 32_000
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The ring rotates; a pending put-back is pushed past the next sound.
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
        p.finish();
        let r = ring.display();
        let mut want = String::new();
        for n in [0, 1, 2, 3, 0] {
            want += &format!("AoVol -10\naudioplay 1 {r}/say-{n}.wav\n");
        }
        want += "AoVol 0\n";
        assert_eq!(std::fs::read_to_string(&fifo).unwrap(), want);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// OFF or unknown: nothing sent; volume 0: nothing sent. The lab level plays anyway, at
    /// -33 dB, and puts OFF back.
    #[test]
    fn off_is_never_overridden_except_in_the_lab() {
        let d = tmp("off");
        let (mut p, fifo, ring) = cardv(&d, Some(b"Camera.Menu.ApkGetVol=OFF;;\n"));
        let s = vec![0i16; 16_000];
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
        p.tick(10.0);
        let r = ring.display();
        assert_eq!(
            std::fs::read_to_string(&fifo).unwrap(),
            format!("AoVol -33\naudioplay 1 {r}/say-0.wav\nAoVol -100\n")
        );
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
        assert_eq!(q.next_tick(), None);
        assert!(
            std::fs::read_to_string(&fifo2)
                .unwrap()
                .starts_with("AoVol -33\naudioplay")
        );
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_dir_all(&d2).unwrap();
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
}
