//! The speaker for other services (RECORDERD-VALIDATION G3): `/tmp/recorderd-audio.sock`, as
//! speedcam/README.md "recorderd audio socket" and docs/CONTRACTS.md "Audio, recorderd boots"
//! define it.
//!
//! - One request per connection: a JSON line of at most [`MAX_LINE`] bytes,
//!   `{"op":"play","volume":1-100,"bytes":N[,"force":true]}`, then exactly `N` bytes of WAV
//!   (RIFF/WAVE, PCM s16le, mono, 16,000 Hz, `N` ≤ [`MAX_WAV`]).
//! - The clip plays at the lower of `volume` and the `speaker_volume` setting; with the speaker
//!   off it is refused (`speaker_off`) unless `force` (speedcamd: its lab bench, and its
//!   `speedcam_speak_when_speaker_off` retry at 40), which plays it at `volume`.
//!   One clip plays and at most one waits behind it (`busy` beyond that).
//! - One reply line once the clip is queued: `{"ok":true,"duration_ms":D,"volume":applied}`, or
//!   `{"ok":false,"error":"speaker_off|busy|bad_clip|invalid_value|unavailable","message":…}`.
//! - Recording is never touched: the microphone, its track and the clips go on as they are.
//!
//! The level scale is speedcam's (`speedcam::player::volume_db`): 100 → 0 dB, 70 → -10 dB,
//! 40 → -20 dB, 1 → -33 dB.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::hal::SoundOut;

/// The socket.
pub const SOCKET: &str = "/tmp/recorderd-audio.sock";
/// Largest request line.
pub const MAX_LINE: usize = 256;
/// Largest WAV (16 s at 16 kHz mono 16-bit, plus the header).
pub const MAX_WAV: usize = 524_288;
/// Sample rate.
pub const RATE: u32 = 16_000;
/// How long a client may take to send its request (speedcamd waits 2 s for the reply).
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Clips held at once: the one playing and one waiting.
const DEPTH: usize = 2;

/// The gain in dB for a 1–100 level (speedcam's scale: 100 → 0, 70 → -10, 40 → -20, 1 → -33).
pub fn volume_db(v: u32) -> i32 {
    ((f64::from(v.min(100)) - 100.0) / 3.0).round() as i32
}

/// The samples of a WAV in the one format accepted (PCM s16le, mono, 16 kHz).
pub fn parse_wav(b: &[u8]) -> Result<Vec<i16>, String> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let mut at = 12;
    let mut fmt_ok = false;
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let len = u32_at(at + 4) as usize;
        let body = at + 8;
        let end = body.checked_add(len).ok_or("chunk length overflows")?;
        if id == b"fmt " {
            if len < 16 || end > b.len() {
                return Err("short fmt chunk".into());
            }
            let (format, chans, rate, bits) = (
                u16_at(body),
                u16_at(body + 2),
                u32_at(body + 4),
                u16_at(body + 14),
            );
            if format != 1 || chans != 1 || rate != RATE || bits != 16 {
                return Err(format!(
                    "format {format}, {chans} channels, {rate} Hz, {bits} bit: \
                     want PCM, mono, {RATE} Hz, 16 bit"
                ));
            }
            fmt_ok = true;
        } else if id == b"data" {
            if !fmt_ok {
                return Err("data before fmt".into());
            }
            // A streamed WAV may give a data length past the end: take what is there.
            let data = &b[body..end.min(b.len())];
            if data.len() < 2 {
                return Err("no samples".into());
            }
            return Ok(data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c))
                .collect());
        }
        // The last chunk: nothing follows, and past the end of the file the sums below could
        // wrap on the 32-bit camera and start over.
        if end >= b.len() {
            break;
        }
        // Chunks are padded to an even length.
        at = end + (len & 1);
    }
    Err("no data chunk".into())
}

/// A request line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// 1–100.
    pub volume: u32,
    /// WAV bytes that follow.
    pub bytes: usize,
    /// Play even with the speaker off (lab).
    pub force: bool,
}

/// A refusal: the error code and a message.
pub type Refusal = (&'static str, String);

/// Parses a request line.
pub fn parse_request(line: &[u8]) -> Result<Request, Refusal> {
    let bad = |m: &str| ("invalid_value", m.to_string());
    let v: Value = serde_json::from_slice(line).map_err(|e| bad(&format!("bad JSON: {e}")))?;
    if v.get("op").and_then(Value::as_str) != Some("play") {
        return Err(bad("unknown op (only \"play\")"));
    }
    let volume = v
        .get("volume")
        .and_then(Value::as_u64)
        .filter(|n| (1..=100).contains(n))
        .ok_or_else(|| bad("volume must be 1-100"))? as u32;
    let bytes = v
        .get("bytes")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .ok_or_else(|| bad("bytes must be a positive number"))?;
    if bytes > MAX_WAV as u64 {
        return Err(("bad_clip", format!("{bytes} bytes: at most {MAX_WAV}")));
    }
    let force = match v.get("force") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad("force must be true or false")),
    };
    Ok(Request {
        volume,
        bytes: bytes as usize,
        force,
    })
}

/// The level a request plays at, given the `speaker_volume` setting.
pub fn applied_volume(req: &Request, speaker: u32) -> Result<u32, Refusal> {
    match (speaker, req.force) {
        (0, false) => Err(("speaker_off", "speaker volume is off".into())),
        (0, true) => Ok(req.volume),
        (s, _) => Ok(req.volume.min(s)),
    }
}

struct Clip {
    pcm: Vec<i16>,
    db: i32,
}

#[derive(Default)]
struct Queue {
    clips: VecDeque<Clip>,
    playing: bool,
}

/// The player: a thread that owns the speaker and plays queued clips in order.
#[derive(Clone)]
pub struct Speaker {
    q: Arc<(Mutex<Queue>, Condvar)>,
}

impl Speaker {
    /// Starts the player thread on `out`.
    pub fn start(mut out: Box<dyn SoundOut>) -> io::Result<Self> {
        let q: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let qq = q.clone();
        std::thread::Builder::new()
            .name("speaker".into())
            .spawn(move || {
                loop {
                    let clip = {
                        let (m, cv) = &*qq;
                        let mut g = m.lock().expect("speaker queue");
                        g.playing = false;
                        loop {
                            if let Some(c) = g.clips.pop_front() {
                                g.playing = true;
                                break c;
                            }
                            g = cv.wait(g).expect("speaker queue");
                        }
                    };
                    if let Err(e) = out.play(&clip.pcm, clip.db) {
                        eprintln!("recorderd: speaker: {e}");
                    }
                }
            })?;
        Ok(Self { q })
    }

    /// Queues a clip, or `busy` when one plays and one already waits.
    fn enqueue(&self, pcm: Vec<i16>, db: i32) -> Result<(), Refusal> {
        let (m, cv) = &*self.q;
        let mut g = m.lock().expect("speaker queue");
        if g.clips.len() + usize::from(g.playing) >= DEPTH {
            return Err(("busy", "a clip is already waiting".into()));
        }
        g.clips.push_back(Clip { pcm, db });
        cv.notify_one();
        Ok(())
    }

    /// True while a clip plays or waits.
    pub fn busy(&self) -> bool {
        let g = self.q.0.lock().expect("speaker queue");
        g.playing || !g.clips.is_empty()
    }
}

/// Handles one request: reads it, queues the clip and answers.
pub fn handle<S: Read + Write>(
    conn: &mut S,
    speaker: Option<&Speaker>,
    speaker_volume: u32,
) -> io::Result<()> {
    let reply = match request(conn, speaker, speaker_volume) {
        Ok((duration_ms, volume)) => {
            json!({"ok": true, "duration_ms": duration_ms, "volume": volume})
        }
        Err((code, message)) => json!({"ok": false, "error": code, "message": message}),
    };
    let mut line = reply.to_string();
    line.push('\n');
    conn.write_all(line.as_bytes())
}

fn request<S: Read>(
    conn: &mut S,
    speaker: Option<&Speaker>,
    speaker_volume: u32,
) -> Result<(u64, u32), Refusal> {
    let mut r = BufReader::new(conn.take((MAX_LINE + 1) as u64));
    let mut line = Vec::new();
    r.read_until(b'\n', &mut line)
        .map_err(|e| ("invalid_value", format!("reading the request: {e}")))?;
    if line.last() != Some(&b'\n') {
        return Err((
            "invalid_value",
            format!("no request line of at most {MAX_LINE} bytes"),
        ));
    }
    let req = parse_request(&line)?;
    // The bytes the line reader already took, then the rest from the connection.
    let mut wav = r.buffer().to_vec();
    let conn = r.into_inner().into_inner();
    if wav.len() > req.bytes {
        return Err(("bad_clip", "more bytes than announced".into()));
    }
    let mut rest = vec![0u8; req.bytes - wav.len()];
    conn.read_exact(&mut rest)
        .map_err(|e| ("bad_clip", format!("{} bytes announced: {e}", req.bytes)))?;
    wav.extend_from_slice(&rest);
    let Some(speaker) = speaker else {
        return Err(("unavailable", "no audio out in this run".into()));
    };
    let pcm = parse_wav(&wav).map_err(|e| ("bad_clip", e))?;
    let volume = applied_volume(&req, speaker_volume)?;
    let duration_ms = pcm.len() as u64 * 1000 / u64::from(RATE);
    speaker.enqueue(pcm, volume_db(volume))?;
    Ok((duration_ms, volume))
}

/// Serves the socket at `path` (mode 0660, group `group` when given and known, else 0600) on a
/// thread of its own.
/// `speaker_volume` reads the current setting. Clients are served one at a time, each with
/// [`READ_TIMEOUT`] to send its request.
pub fn serve(
    path: &Path,
    group: Option<&str>,
    speaker: Option<Speaker>,
    speaker_volume: impl Fn() -> u32 + Send + 'static,
) -> io::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    // Without its group the socket stays root's: speedcamd's alerts go silent, recording goes on.
    if let Some(g) = group
        && let Err(e) = crate::ipc::share_socket(path, g)
    {
        eprintln!("recorderd: audio socket group {g}: {e} (root only)");
    }
    std::thread::Builder::new()
        .name("audio-socket".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn): io::Result<UnixStream> = conn else {
                    continue;
                };
                let _ = conn.set_read_timeout(Some(READ_TIMEOUT));
                let _ = conn.set_write_timeout(Some(READ_TIMEOUT));
                if let Err(e) = handle(&mut conn, speaker.as_ref(), speaker_volume()) {
                    eprintln!("recorderd: audio socket: {e}");
                }
            }
        })?;
    Ok(())
}

/// The voice packs recorderd's own prompts come from, first found first (docs/CONTRACTS.md
/// "Voice prompts"): the one the app installed (camweb's data directory), then the built-in.
pub fn default_packs() -> Vec<std::path::PathBuf> {
    vec![
        "/data/camweb/voice/active.dttvoice".into(),
        "/customer/.dtt/voice/en.dttvoice".into(),
    ]
}

/// recorderd's own prompts ([`crate::presence::Prompter`]): the clip from the first voice pack
/// that has it, through the speaker at the `speaker_volume` setting (0 = off: nothing plays).
/// The pack is read on a thread of its own when a prompt is due (at most a few a minute), so
/// the engine never waits on the flash. A pack that is missing or damaged, a full queue or no
/// such clip is logged and the prompt dropped; recording is never touched.
pub struct PackPrompter {
    speaker: Speaker,
    packs: Arc<Vec<std::path::PathBuf>>,
    volume: Arc<dyn Fn() -> u32 + Send + Sync>,
}

impl PackPrompter {
    /// Prompts through `speaker` from `packs`, at `volume()` (1–100, 0 = off).
    pub fn new(
        speaker: Speaker,
        packs: Vec<std::path::PathBuf>,
        volume: impl Fn() -> u32 + Send + Sync + 'static,
    ) -> Self {
        Self {
            speaker,
            packs: Arc::new(packs),
            volume: Arc::new(volume),
        }
    }

    /// The decoded clip `id` from the first pack that has it.
    fn clip(packs: &[std::path::PathBuf], id: &str) -> Result<Vec<i16>, String> {
        let mut why = Vec::new();
        for p in packs {
            let max = dtt_core::voicepack::MAX_PACK_BYTES;
            let bytes = match crate::identity::read_bounded(p, max) {
                Ok(b) => b,
                Err(e) => {
                    why.push(format!("{}: {e}", p.display()));
                    continue;
                }
            };
            let pack = match dtt_core::voicepack::parse(&bytes) {
                Ok(pk) => pk,
                Err(e) => {
                    why.push(format!("{}: {}", p.display(), e.reason()));
                    continue;
                }
            };
            match pack.clip(&bytes, id) {
                Some(wav) => return dtt_core::voicepack::decode_clip(wav),
                None => why.push(format!("{}: no clip {id}", p.display())),
            }
        }
        Err(why.join("; "))
    }
}

impl crate::presence::Prompter for PackPrompter {
    fn say(&mut self, id: &str) {
        let volume = (self.volume)();
        if volume == 0 {
            eprintln!("recorderd: prompt {id}: speaker off");
            return;
        }
        let (speaker, packs, owned) = (self.speaker.clone(), self.packs.clone(), id.to_owned());
        let spawned = std::thread::Builder::new()
            .name("prompt".into())
            .spawn(move || {
                let id = owned;
                let r = Self::clip(&packs, &id).and_then(|pcm| {
                    speaker
                        .enqueue(pcm, volume_db(volume.min(100)))
                        .map_err(|(code, m)| format!("{code}: {m}"))
                });
                match r {
                    Ok(()) => eprintln!("recorderd: prompt {id} at volume {volume}"),
                    Err(e) => eprintln!("recorderd: prompt {id} not played: {e}"),
                }
            });
        if let Err(e) = spawned {
            eprintln!("recorderd: prompt {id}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A WAV as speedcam's `speech::wav` writes it (44-byte header).
    fn wav(samples: &[i16]) -> Vec<u8> {
        let data = samples.len() * 2;
        let mut b = Vec::with_capacity(44 + data);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data as u32).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&RATE.to_le_bytes());
        b.extend_from_slice(&(RATE * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data as u32).to_le_bytes());
        for s in samples {
            b.extend_from_slice(&s.to_le_bytes());
        }
        b
    }

    /// Records each clip's length and gain; each play blocks until the test releases it.
    struct Gate {
        played: mpsc::Sender<(usize, i32)>,
        go: Arc<Mutex<mpsc::Receiver<()>>>,
    }

    impl SoundOut for Gate {
        fn play(&mut self, pcm: &[i16], db: i32) -> io::Result<()> {
            let _ = self.played.send((pcm.len(), db));
            let _ = self.go.lock().unwrap().recv();
            Ok(())
        }
    }

    fn gate() -> (Speaker, mpsc::Receiver<(usize, i32)>, mpsc::Sender<()>) {
        let (ptx, prx) = mpsc::channel();
        let (gtx, grx) = mpsc::channel();
        let s = Speaker::start(Box::new(Gate {
            played: ptx,
            go: Arc::new(Mutex::new(grx)),
        }))
        .unwrap();
        (s, prx, gtx)
    }

    /// A request as a client sends it: the line, then the WAV.
    fn send(req: Value, body: &[u8]) -> io::Cursor<Vec<u8>> {
        let mut b = req.to_string().into_bytes();
        b.push(b'\n');
        b.extend_from_slice(body);
        io::Cursor::new(b)
    }

    /// Runs one request against `speaker` and returns the reply.
    fn call(speaker: Option<&Speaker>, setting: u32, req: Value, body: &[u8]) -> Value {
        struct Duplex {
            input: io::Cursor<Vec<u8>>,
            output: Vec<u8>,
        }
        impl Read for Duplex {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.input.read(b)
            }
        }
        impl Write for Duplex {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.output.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut d = Duplex {
            input: send(req, body),
            output: Vec::new(),
        };
        handle(&mut d, speaker, setting).unwrap();
        assert_eq!(d.output.last(), Some(&b'\n'), "one line");
        serde_json::from_slice(&d.output).unwrap()
    }

    /// The rear prompts come from the first pack that has them, at the speaker setting; with
    /// the speaker off nothing plays.
    #[test]
    fn rear_prompts_play_from_the_voice_pack() {
        use crate::presence::Prompter as _;
        let dir = std::env::temp_dir().join(format!("rd-prompt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pack = dir.join("en.dttvoice");
        std::fs::write(
            &pack,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../voice/packs/en.dttvoice"
            )),
        )
        .unwrap();
        let (s, played, go) = gate();
        let level = Arc::new(std::sync::atomic::AtomicU32::new(70));
        let l = level.clone();
        let mut p = PackPrompter::new(s, vec![dir.join("missing.dttvoice"), pack], move || {
            l.load(std::sync::atomic::Ordering::Relaxed)
        });
        p.say("rear_lost");
        let (len, db) = played.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(len > 8000, "a spoken clip, {len} samples");
        assert_eq!(db, -10);
        go.send(()).unwrap();
        level.store(0, std::sync::atomic::Ordering::Relaxed);
        p.say("rear_back");
        assert!(played.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(PackPrompter::clip(&[dir.join("missing.dttvoice")], "rear_back").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Chunk lengths up to the largest a header can hold, at both kinds of offset: the file
    /// ends there. (On the 32-bit camera the next offset wrapped to 0 with an odd length and
    /// the parser never came back; here the sums cannot wrap.)
    #[test]
    fn a_chunk_that_ends_past_the_file_is_the_last_one() {
        for len in [
            u32::MAX,
            u32::MAX - 19,
            u32::MAX - 20,
            u32::MAX - 21,
            1 << 31,
            9,
            8,
        ] {
            let mut b = b"RIFF\0\0\0\0WAVEjunk".to_vec();
            b.extend_from_slice(&len.to_le_bytes());
            b.extend_from_slice(&[0; 8]);
            assert_eq!(parse_wav(&b).unwrap_err(), "no data chunk", "{len}");
        }
    }

    #[test]
    fn the_level_scale_is_speedcams() {
        assert_eq!(volume_db(100), 0);
        assert_eq!(volume_db(70), -10);
        assert_eq!(volume_db(40), -20);
        assert_eq!(volume_db(10), -30);
        assert_eq!(volume_db(1), -33);
    }

    #[test]
    fn only_16_khz_mono_pcm_is_played() {
        let w = wav(&[1, -2, 3]);
        assert_eq!(parse_wav(&w).unwrap(), vec![1, -2, 3]);
        let mut stereo = w.clone();
        stereo[22] = 2;
        assert!(parse_wav(&stereo).unwrap_err().contains("2 channels"));
        let mut rate = w.clone();
        rate[24..28].copy_from_slice(&8000u32.to_le_bytes());
        assert!(parse_wav(&rate).is_err());
        assert!(parse_wav(b"RIFF....WAVEdata").is_err());
        assert!(parse_wav(&w[..40]).is_err(), "no data chunk");
    }

    #[test]
    fn bad_requests_name_their_error() {
        let code = |line: &str| parse_request(line.as_bytes()).unwrap_err().0;
        assert_eq!(code("not json"), "invalid_value");
        assert_eq!(
            code(r#"{"op":"say","volume":5,"bytes":50}"#),
            "invalid_value"
        );
        assert_eq!(
            code(r#"{"op":"play","volume":0,"bytes":50}"#),
            "invalid_value"
        );
        assert_eq!(
            code(r#"{"op":"play","volume":101,"bytes":50}"#),
            "invalid_value"
        );
        assert_eq!(code(r#"{"op":"play","volume":5}"#), "invalid_value");
        assert_eq!(
            code(r#"{"op":"play","volume":5,"bytes":524289}"#),
            "bad_clip"
        );
        let r = parse_request(br#"{"op":"play","volume":5,"bytes":50,"force":true}"#).unwrap();
        assert!(r.force);
    }

    #[test]
    fn plays_at_the_lower_level_and_refuses_with_the_speaker_off() {
        let (s, played, go) = gate();
        let w = wav(&vec![0; 16_000]);
        let r = call(
            Some(&s),
            40,
            json!({"op":"play","volume":70,"bytes":w.len()}),
            &w,
        );
        assert_eq!(r, json!({"ok": true, "duration_ms": 1000, "volume": 40}));
        assert_eq!(played.recv().unwrap(), (16_000, -20));
        go.send(()).unwrap();
        let r = call(
            Some(&s),
            0,
            json!({"op":"play","volume":70,"bytes":w.len()}),
            &w,
        );
        assert_eq!(r["error"], "speaker_off");
        // Lab: --volume-min plays at 1 even with the speaker off.
        let r = call(
            Some(&s),
            0,
            json!({"op":"play","volume":1,"bytes":w.len(),"force":true}),
            &w,
        );
        assert_eq!(r["volume"], 1);
        assert_eq!(played.recv().unwrap(), (16_000, -33));
        go.send(()).unwrap();
    }

    #[test]
    fn one_plays_one_waits_the_third_is_busy() {
        let (s, played, go) = gate();
        let w = wav(&[0; 160]);
        let req = json!({"op":"play","volume":100,"bytes":w.len()});
        assert_eq!(call(Some(&s), 100, req.clone(), &w)["ok"], true);
        played.recv().unwrap(); // the first is playing (held by the gate)
        assert_eq!(call(Some(&s), 100, req.clone(), &w)["ok"], true);
        assert_eq!(call(Some(&s), 100, req.clone(), &w)["error"], "busy");
        go.send(()).unwrap();
        played.recv().unwrap(); // the second plays
        assert_eq!(call(Some(&s), 100, req, &w)["ok"], true, "room again");
        go.send(()).unwrap();
        played.recv().unwrap();
        go.send(()).unwrap();
    }

    #[test]
    fn short_and_foreign_bodies_are_bad_clips_and_no_speaker_is_unavailable() {
        let (s, _played, _go) = gate();
        let w = wav(&[0; 160]);
        let short = call(
            Some(&s),
            70,
            json!({"op":"play","volume":5,"bytes":w.len() + 10}),
            &w,
        );
        assert_eq!(short["error"], "bad_clip");
        let junk = vec![7u8; 100];
        let r = call(
            Some(&s),
            70,
            json!({"op":"play","volume":5,"bytes":100}),
            &junk,
        );
        assert_eq!(r["error"], "bad_clip");
        let r = call(
            None,
            70,
            json!({"op":"play","volume":5,"bytes":w.len()}),
            &w,
        );
        assert_eq!(r["error"], "unavailable");
        assert!(!s.busy());
    }

    #[test]
    fn the_socket_answers_a_client_like_speedcamd() {
        let dir = std::env::temp_dir().join(format!("rd-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.sock");
        let (s, played, go) = gate();
        serve(&path, None, Some(s), || 70).unwrap();
        let w = wav(&vec![100; 3200]);
        let mut c = UnixStream::connect(&path).unwrap();
        let mut line = json!({"op":"play","volume":100,"bytes":w.len()}).to_string();
        line.push('\n');
        c.write_all(line.as_bytes()).unwrap();
        c.write_all(&w).unwrap();
        let mut reply = String::new();
        BufReader::new(&c).read_line(&mut reply).unwrap();
        let v: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(v, json!({"ok": true, "duration_ms": 200, "volume": 70}));
        assert_eq!(played.recv().unwrap(), (3200, -10));
        go.send(()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "no group given: root's only");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
