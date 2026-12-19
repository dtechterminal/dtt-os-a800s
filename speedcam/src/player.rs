//! Sound through the stock recorder (Phase 1): cardv owns the speaker (MI_AO device 0, opened
//! at its start), so speedcamd never touches the audio hardware. It writes a 16 kHz mono PCM
//! WAV to tmpfs and asks cardv to play it over its control FIFO, exactly as the stock UI did
//! for its button clicks (docs/CONTRACTS.md "Speed cameras", "Audio through cardv"):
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
//! `AoVol` is global: it is also the volume of cardv's own sounds, which the owner sets with
//! the stock *Speaker volume* (nvconf `Camera.Menu.ApkGetVol`, `OFF` on a camera set up by the
//! stock UI). So once an announcement has played, the stock level is put back
//! ([`Player::tick`]), read from cardv's settings store each time; when the store cannot be
//! read, nothing is put back (logged once).

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::speech;

/// Files in the ring.
pub const RING: usize = 4;
/// `AoVol` is sent again after this long, in case cardv started again (seconds).
pub const VOLUME_REFRESH_S: f64 = 300.0;

/// The stock volume is put back this long after an announcement's estimated end (seconds):
/// cardv may start it late, and a change while it plays could cut its tail.
pub const RESTORE_AFTER_S: f64 = 1.5;
/// cardv's settings store in RAM (Phase 1; CONTRACTS "Stock recorder status").
pub const STOCK_STORE: &str = "/tmp/cgi_config.bin";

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
        b"OFF" => Some(-100),
        b"VOL4" => Some(-20),
        b"VOL7" => Some(-10),
        b"VOL10" => Some(0),
        _ => None,
    }
}

/// cardv's volume in dB for a 0–100 setting: 100 → 0 dB, 70 → -10, 40 → -20 (the stock
/// app's High/Medium/Low), 10 → -30. 0 is not played at all.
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

/// The FIFO player.
#[derive(Debug)]
pub struct Player {
    fifo: PathBuf,
    dir: PathBuf,
    next: usize,
    last_volume: Option<(i32, f64)>,
    /// Monotonic time the current sound ends (estimate).
    pub busy_until: f64,
    /// cardv was not there last time (logged once).
    absent_logged: bool,
    /// cardv's settings store, for the stock volume (`None`: never put back).
    stock_store: Option<PathBuf>,
    /// The stock volume to put back, and when.
    restore: Option<(i32, f64)>,
    stock_unknown_logged: bool,
}

impl Player {
    pub fn new(fifo: PathBuf, dir: PathBuf) -> Player {
        Player {
            fifo,
            dir,
            next: 0,
            last_volume: None,
            busy_until: 0.0,
            absent_logged: false,
            stock_store: None,
            restore: None,
            stock_unknown_logged: false,
        }
    }

    /// Puts the stock volume back after each announcement, read from `store`.
    pub fn with_stock_store(mut self, store: PathBuf) -> Player {
        self.stock_store = Some(store);
        self
    }

    fn read_stock_db(&mut self) -> Option<i32> {
        let store = self.stock_store.as_ref()?;
        let db = std::fs::read(store).ok().and_then(|b| stock_db(&b));
        if db.is_none() && !self.stock_unknown_logged {
            eprintln!(
                "speedcamd: stock speaker volume not found in {}; it is not put back",
                store.display()
            );
            self.stock_unknown_logged = true;
        }
        db
    }

    /// Puts the stock volume back once the last announcement is over (call every loop).
    pub fn tick(&mut self, now: f64) {
        if let Some((db, at)) = self.restore
            && now >= at
        {
            self.restore = None;
            if self.send(&format!("AoVol {db}")).is_ok() {
                self.last_volume = Some((db, now));
            } else {
                self.last_volume = None;
            }
        }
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

    fn send(&mut self, line: &str) -> io::Result<()> {
        debug_assert!(!line.contains('\n'));
        let mut f = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_APPEND)
            .open(&self.fifo)?;
        // One write of less than PIPE_BUF: atomic next to other writers (camweb, stockbridge).
        f.write_all(format!("{line}\n").as_bytes())
    }

    /// Plays `samples` at `volume` (0–100). Returns whether it was handed to cardv.
    pub fn play(&mut self, samples: &[i16], volume: u8, now: f64) -> bool {
        if volume == 0 || samples.is_empty() {
            return false;
        }
        let res = (|| -> io::Result<()> {
            std::fs::create_dir_all(&self.dir)?;
            let path = self.dir.join(format!("say-{}.wav", self.next % RING));
            if !safe_path(&self.dir, &path) {
                return Err(io::Error::other(format!("refused path {}", path.display())));
            }
            // Written in place: a ring file is only reused RING announcements later.
            std::fs::write(&path, speech::wav(samples))?;
            let db = volume_db(volume);
            if self
                .last_volume
                .is_none_or(|(v, t)| v != db || now - t > VOLUME_REFRESH_S)
            {
                self.send(&format!("AoVol {db}"))?;
                self.last_volume = Some((db, now));
            }
            self.send(&format!("audioplay 1 {}", path.display()))?;
            self.next += 1;
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.absent_logged = false;
                self.busy_until = self.busy_until.max(now)
                    + speech::seconds(samples)
                    + crate::engine::AUDIO_LATENCY_S;
                let ours = volume_db(volume);
                self.restore = self
                    .read_stock_db()
                    .filter(|&db| db != ours)
                    .map(|db| (db, self.busy_until + RESTORE_AFTER_S));
                true
            }
            Err(e) => {
                // ENXIO: the FIFO has no reader (cardv not running).
                if !self.absent_logged {
                    eprintln!(
                        "speedcamd: cannot play through {}: {e}",
                        self.fifo.display()
                    );
                    self.absent_logged = true;
                }
                self.last_volume = None;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("speedcam-player-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn volumes() {
        assert_eq!(volume_db(100), 0);
        assert_eq!(volume_db(70), -10);
        assert_eq!(volume_db(40), -20);
        assert_eq!(volume_db(10), -30);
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

    /// A plain file stands in for the FIFO: the commands, in order, one per line.
    #[test]
    fn commands_and_ring() {
        let d = tmp("ring");
        let fifo = d.join("fifo");
        std::fs::write(&fifo, b"").unwrap();
        let ring = d.join("ring");
        let mut p = Player::new(fifo.clone(), ring.clone());
        let s = vec![100i16; 16_000];
        assert!(p.play(&s, 70, 10.0));
        assert!((p.busy_s(10.0) - 1.4).abs() < 1e-9);
        // Same volume again within the refresh: no AoVol.
        for i in 0..4 {
            assert!(p.play(&s, 70, 11.0 + i as f64));
        }
        assert!(p.play(&s, 40, 20.0));
        assert!(!p.play(&s, 0, 21.0));
        let text = std::fs::read_to_string(&fifo).unwrap();
        let r = ring.display();
        assert_eq!(
            text,
            format!(
                "AoVol -10\naudioplay 1 {r}/say-0.wav\naudioplay 1 {r}/say-1.wav\naudioplay 1 {r}/say-2.wav\naudioplay 1 {r}/say-3.wav\naudioplay 1 {r}/say-0.wav\nAoVol -20\naudioplay 1 {r}/say-1.wav\n"
            )
        );
        let w = std::fs::read(ring.join("say-1.wav")).unwrap();
        assert_eq!(w.len(), 44 + 32_000);
        // No reader / no FIFO: refused, nothing blocks.
        let mut q = Player::new(d.join("missing/fifo"), ring);
        assert!(!q.play(&s, 70, 0.0));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The stock level goes back after the announcement; the next one sets ours again.
    #[test]
    fn stock_volume_is_put_back() {
        assert_eq!(
            stock_db(b"\x01\x00Camera.Menu.ApkGetMic=ON;;\nCamera.Menu.ApkGetVol=OFF;;\n"),
            Some(-100)
        );
        assert_eq!(stock_db(b"Camera.Menu.ApkGetVol=VOL7;;"), Some(-10));
        assert_eq!(stock_db(b"Camera.Menu.ApkGetVol=VOL99;;"), None);
        assert_eq!(stock_db(b"nothing"), None);
        let d = tmp("restore");
        std::fs::create_dir_all(&d).unwrap();
        let fifo = d.join("fifo");
        std::fs::write(&fifo, b"").unwrap();
        let store = d.join("cgi_config.bin");
        std::fs::write(&store, b"Camera.Menu.ApkGetVol=OFF;;\n").unwrap();
        let ring = d.join("ring");
        let mut p = Player::new(fifo.clone(), ring.clone()).with_stock_store(store.clone());
        let s = vec![0i16; 16_000];
        assert!(p.play(&s, 70, 10.0));
        p.tick(12.0);
        p.tick(12.95); // 10 + 1 s + 0.4 s latency + 1.5 s
        p.tick(13.0);
        assert!(p.play(&s, 70, 20.0));
        // Stock already at our level: nothing to put back.
        std::fs::write(&store, b"Camera.Menu.ApkGetVol=VOL7;;\n").unwrap();
        p.tick(30.0);
        assert!(p.play(&s, 70, 40.0));
        p.tick(50.0);
        // Pending at exit: put back at once.
        std::fs::write(&store, b"Camera.Menu.ApkGetVol=VOL10;;\n").unwrap();
        assert!(p.play(&s, 40, 60.0));
        p.finish();
        let r = ring.display();
        assert_eq!(
            std::fs::read_to_string(&fifo).unwrap(),
            format!(
                "AoVol -10\naudioplay 1 {r}/say-0.wav\nAoVol -100\n\
                 AoVol -10\naudioplay 1 {r}/say-1.wav\nAoVol -100\n\
                 AoVol -10\naudioplay 1 {r}/say-2.wav\n\
                 AoVol -20\naudioplay 1 {r}/say-3.wav\nAoVol 0\n"
            )
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A real FIFO with no reader: the open fails at once (ENXIO) instead of blocking.
    #[test]
    fn fifo_without_reader_does_not_block() {
        let d = tmp("nr");
        std::fs::create_dir_all(&d).unwrap();
        let fifo = d.join("cardv_fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mut p = Player::new(fifo, d.join("ring"));
        let t = std::time::Instant::now();
        assert!(!p.play(&[1, 2, 3], 70, 0.0));
        assert!(t.elapsed().as_millis() < 500);
    }
}
