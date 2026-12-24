//! `recorderd` command line.
//!
//! ```text
//! recorderd run [--sd /mnt/mmc] [--data /data] [--socket /tmp/recorderd.sock] [--socket-group G]
//!               [--audio-socket /tmp/recorderd-audio.sock [--audio-socket-group G]]
//!               [--powerd /tmp/powerd.sock] [--lib DIR] [--seconds N]
//!               [--gps /dev/ttyS3|none] [--gps-socket /tmp/gps.sock] [--gps-hz 2|5|10]
//!               [--gsensor /dev/i2c-2|none] [--no-osd] [--perfd-socket PATH|none]
//!               [--display [--display-rear]] [--ready-file PATH] [--zone-file PATH] [--rtc /dev/rtc0]
//!               [--osd-format argb4444|i8|i4|i4hi]
//!               [--lab-restart-front S[,EVERY,COUNT]] [--lab-restart-rear S[,EVERY,COUNT]]
//!               [--lab-front-mode 2160p30|1440p30|1080p60]
//!               [--lab-card-stall on|MS@S[,MS@S…]] [--writeback paced|kernel]
//!               [--writer-mb 16..64] [--venc-read cached|direct|verify]
//!               [--venc-layout trust|scan|verify] [--card-io cached|direct]
//!               [--tune KEY=VALUE[,KEY=VALUE…]]
//!                                                               (feature `sigmastar`)
//! recorderd sim --sd DIR --data DIR [--media DIR] [--seconds N] [--speed X] [--socket PATH]
//!               [--powerd PATH] [--audio aac|pcm|none] [--capacity-mb N]
//!               [--impact SECONDS:G]... [--power-loss SECONDS] [--start-utc now|EPOCH_S]
//!               [--writeback paced|kernel]
//! recorderd recover --sd DIR
//! recorderd verify-log --data DIR
//! recorderd call --socket PATH '{"op":"status"}' [--out FILE]
//! recorderd mi-probe [--lib DIR] [--sys-init]      (feature `sigmastar`, read-only)
//! recorderd hw-test [--seconds N] [--out DIR] [--lib DIR] [--no-iq] [--no-osd] [--no-jpeg]
//!                   [--no-mic] [--rear-display N] [--osd-load worst|idle] [--osd-format F]
//!                   [--rgn-bench] [--venc-layout]                   (feature `sigmastar`)
//! recorderd ab-test [--variants "stock,sharper,night label:id=v,id=v"] [--settle S]
//!                   [--seconds N] [--out DIR] [--lib DIR]           (feature `sigmastar`)
//! recorderd ab-crops [--in DIR] [--frame N] [--width W] [--height H]   (on the Mac)
//! ```
//!
//! `sim`, `live-probe`, `mi-probe`, `rear-probe`, `hw-test`, `ab-test` and `ab-crops` are bench
//! tools: they exist only with the feature `lab`, which is on by default. os/build.sh leaves
//! it out of the recorderd in every image without lab access (about 104 KB compressed).

use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!(
        "usage: recorderd run|recover|verify-log|call [options]\n\
         run         record on the camera (needs the SigmaStar backend)\n\
         recover     run the boot-time recovery on a card: --sd DIR\n\
         verify-log  check the activity log: --data DIR\n\
         call        one framed socket request, response JSON to stdout, a binary body to\n\
                     --out FILE: --socket PATH '{{\"op\":\"status\"}}' [--out FILE]"
    );
    #[cfg(feature = "lab")]
    eprintln!(
        "bench tools (feature `lab`):\n\
         sim         simulate the camera with ffmpeg-made media: --sd DIR --data DIR [--media DIR]\n\
                     [--seconds N] [--speed X] [--socket PATH] [--powerd PATH]\n\
                     [--audio aac|pcm|none]\n\
                     [--capacity-mb N] [--impact SECONDS:G]... [--power-loss SECONDS]\n\
                     [--start-utc now|EPOCH_S] (default 2026-12-18 09:00:00 UTC)\n\
                     [--writeback paced|kernel]\n\
         live-probe  watch one live stream like a viewer and report its smoothness as JSON\n\
                     (arrival gaps: quantiles, and how many are over 2 and 3 frame periods):\n\
                     [--socket PATH] [--camera front|rear] [--seconds N] [--gap-ms N]\n\
         mi-probe    (sigmastar builds) read-only check of the MI structures: [--lib DIR]\n\
         rear-probe  (sigmastar builds) read-only rear presence signals every 500 ms, one\n\
                     JSON line each, beside the running recorder: [--seconds N] [--every-ms N]\n\
                     [--i2c BUS[:ADDR]|scan] [--vif] [--sys-init] [--lib DIR]\n\
         hw-test     (sigmastar builds) bench capture of every stream, cardv stopped:\n\
                     [--seconds N] [--out DIR] [--no-iq] [--rear-display N]\n\
                     [--osd-load worst|idle] [--osd-format argb4444|i8|i4|i4hi] [--rgn-bench]\n\
                     [--venc-layout]\n\
         ab-test     (sigmastar builds) picture A/B clips, cardv stopped:\n\
                     [--variants LIST] [--settle S] [--seconds N] [--out DIR]\n\
         ab-crops    side-by-side 100% crops of an ab-test run: [--in DIR] [--frame N]"
    );
    ExitCode::from(2)
}

struct Args(Vec<String>);

impl Args {
    fn value(&self, flag: &str) -> Option<String> {
        self.0
            .iter()
            .position(|a| a == flag)
            .and_then(|i| self.0.get(i + 1))
            .cloned()
    }
    #[cfg(feature = "lab")]
    fn values(&self, flag: &str) -> Vec<String> {
        self.0
            .windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].clone())
            .collect()
    }

    /// `--writeback paced|kernel`: who paces the write-back of the fragments (README "Write-back
    /// paced by the card writer"). `None` without the option (`sim` then paces, `run` leaves
    /// it to the kernel: [`recorderd::writer::Writeback::for_run`]); any other value is an
    /// error, so a comparison run cannot record with a setting it did not ask for.
    #[cfg(any(test, feature = "sigmastar", feature = "lab"))]
    fn writeback(&self) -> std::io::Result<Option<recorderd::writer::Writeback>> {
        let bad = |what: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, what);
        let Some(v) = self.value("--writeback") else {
            if self.0.iter().any(|a| a == "--writeback") {
                return Err(bad("--writeback needs paced or kernel".into()));
            }
            return Ok(None);
        };
        match recorderd::writer::Writeback::parse(&v) {
            Some(w) => Ok(Some(w)),
            None => Err(bad(format!("--writeback: `{v}` is not paced or kernel"))),
        }
    }

    /// `--venc-read cached|direct|verify`: how the feeds copy out of the encoders' rings
    /// (README "Cached ring read"). `None` without the option (`run` then reads
    /// cached: [`recorderd::hal::RingRead::for_run`]); any other value is an error, so a
    /// comparison run cannot record with a read it did not ask for.
    #[cfg(any(test, feature = "sigmastar"))]
    fn venc_read(&self) -> std::io::Result<Option<recorderd::hal::RingRead>> {
        let bad = |what: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, what);
        let Some(v) = self.value("--venc-read") else {
            if self.0.iter().any(|a| a == "--venc-read") {
                return Err(bad("--venc-read needs cached, direct or verify".into()));
            }
            return Ok(None);
        };
        match recorderd::hal::RingRead::parse(&v) {
            Some(r) => Ok(Some(r)),
            None => Err(bad(format!(
                "--venc-read: `{v}` is not cached, direct or verify"
            ))),
        }
    }

    /// `--venc-layout trust|scan|verify`: how the feeds find the NAL units in what they
    /// copied (README "NAL units without a scan"). `None` without the option (`run` then
    /// trusts the packs); any other value is an error, as with `--venc-read`.
    #[cfg(any(test, feature = "sigmastar"))]
    fn venc_layout(&self) -> std::io::Result<Option<recorderd::nalus::LayoutMode>> {
        let bad = |what: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, what);
        let Some(v) = self.value("--venc-layout") else {
            if self.0.iter().any(|a| a == "--venc-layout") {
                return Err(bad("--venc-layout needs trust, scan or verify".into()));
            }
            return Ok(None);
        };
        match recorderd::nalus::LayoutMode::parse(&v) {
            Some(m) => Ok(Some(m)),
            None => Err(bad(format!(
                "--venc-layout: `{v}` is not trust, scan or verify"
            ))),
        }
    }

    /// `--card-io cached|direct`: how the main video files get to the card (README "Direct
    /// card writing"). True: directly. Without the option, or `cached`: the page cache.
    #[cfg(any(test, feature = "sigmastar"))]
    fn card_io_direct(&self) -> std::io::Result<bool> {
        let bad = |what: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, what);
        match self.value("--card-io").as_deref() {
            Some("direct") => Ok(true),
            Some("cached") => Ok(false),
            Some(v) => Err(bad(format!("--card-io: `{v}` is not cached or direct"))),
            None if self.0.iter().any(|a| a == "--card-io") => {
                Err(bad("--card-io needs cached or direct".into()))
            }
            None => Ok(false),
        }
    }

    /// `--tune KEY=VALUE[,KEY=VALUE…]`: sets the switches of the CPU work (README "Switches for
    /// the CPU work") and returns the log line with all of them. A list with anything wrong in
    /// it is said there and sets none: unlike the options above it does not end the start. The
    /// launcher and a recorderd from the card may differ in the keys they know, and the
    /// recorder of before the switches is better than no recording.
    #[cfg(any(test, feature = "sigmastar"))]
    fn tune(&self, tune: &recorderd::tune::Tune) -> String {
        let note = match self.value("--tune") {
            Some(list) => match tune.set(&list) {
                Ok(()) => String::new(),
                Err(e) => format!(" (--tune: {e}; none of it is set)"),
            },
            None if self.0.iter().any(|a| a == "--tune") => {
                " (--tune needs KEY=VALUE[,KEY=VALUE...]; nothing is set)".into()
            }
            None => " (no --tune)".into(),
        };
        format!("recorderd: tune: {}{note}", tune.text())
    }
}

/// At most two malloc arenas (glibc; nothing elsewhere). glibc gives each thread that
/// allocates while another holds the lock an arena of its own, up to 8 per core, and keeps
/// what it grew: in a switch boot (sw3, 18 threads) recorderd held 16 of about 1 MB each,
/// RSS 21–27 MB against about 10 MB before three threads were added. Called first in `run`
/// and `sim`, before any thread starts.
fn limit_malloc_arenas() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: mallopt only changes allocator parameters; called before any thread exists.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().cloned() else {
        return usage();
    };
    let a = Args(argv[1..].to_vec());
    if cmd == "run" || cmd == "sim" {
        limit_malloc_arenas();
    }
    // Only these subcommands may load the camera's MI libraries: their load-time constructors
    // reach into the running media stack (README "Client subcommands"). Every other
    // subcommand (`call`, `verify-log`, `recover`, usage) fails rather than load them.
    #[cfg(feature = "sigmastar")]
    if cmd == "run"
        || cfg!(feature = "lab")
            && matches!(
                cmd.as_str(),
                "mi-probe" | "rear-probe" | "hw-test" | "ab-test"
            )
    {
        recorderd::hal::sigmastar::dl::allow_mi_libraries();
    }
    let res = match cmd.as_str() {
        #[cfg(feature = "sigmastar")]
        "run" => camera::run(&a),
        #[cfg(not(feature = "sigmastar"))]
        "run" => Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this build has no camera backend: build with `--features sigmastar` (README, \"SigmaStar integration\"); use `recorderd sim`",
        )),
        #[cfg(feature = "lab")]
        "sim" => sim(&a),
        #[cfg(all(feature = "sigmastar", feature = "lab"))]
        "mi-probe" => {
            let lib = a
                .value("--lib")
                .unwrap_or_else(|| recorderd::hal::sigmastar::dl::DEFAULT_LIB_DIR.into());
            recorderd::hal::sigmastar::probe::run(
                std::path::Path::new(&lib),
                a.0.iter().any(|x| x == "--sys-init"),
            )
            .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()))
        }
        #[cfg(all(feature = "sigmastar", feature = "lab"))]
        "rear-probe" => {
            use recorderd::hal::sigmastar::{dl, rearprobe};
            let lib = a
                .value("--lib")
                .unwrap_or_else(|| dl::DEFAULT_LIB_DIR.into());
            let i2c = match a.value("--i2c").map(|v| rearprobe::parse_i2c(&v)) {
                None => Ok(None),
                Some(Ok(x)) => Ok(Some(x)),
                Some(Err(e)) => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, e)),
            };
            recorderd::sys::install_stop_signals();
            i2c.and_then(|i2c| {
                rearprobe::run(
                    std::path::Path::new(&lib),
                    &rearprobe::Opts {
                        seconds: a.value("--seconds").and_then(|s| s.parse().ok()),
                        every_ms: a
                            .value("--every-ms")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(500),
                        i2c,
                        vif: a.0.iter().any(|x| x == "--vif"),
                        sys_init: a.0.iter().any(|x| x == "--sys-init"),
                    },
                )
            })
        }
        #[cfg(feature = "lab")]
        "ab-crops" => {
            let dir = PathBuf::from(a.value("--in").unwrap_or_else(|| ".".into()));
            let num = |f: &str, d: u32| a.value(f).and_then(|s| s.parse().ok()).unwrap_or(d);
            recorderd::abcrops::run(
                &dir,
                num("--frame", 60),
                num("--width", 3840),
                num("--height", 2160),
            )
            .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()))
        }
        #[cfg(all(feature = "sigmastar", feature = "lab"))]
        "ab-test" => {
            use recorderd::hal::sigmastar::ab;
            let list = a
                .value("--variants")
                .unwrap_or_else(|| "stock,sharper,night".into());
            let variants: Result<Vec<_>, _> = list
                .split(' ')
                .filter(|x| !x.is_empty())
                .flat_map(|g| {
                    // Presets may be comma-separated; custom variants (with ':') are separated by spaces.
                    if g.contains(':') {
                        vec![ab::parse_variant(g)]
                    } else {
                        g.split(',').map(ab::parse_variant).collect()
                    }
                })
                .collect();
            match variants {
                Ok(v) => {
                    let mut cfg = recorderd::hal::sigmastar::BackendConfig {
                        mic: false,
                        ..Default::default()
                    };
                    if let Some(l) = a.value("--lib") {
                        cfg.lib_dir = l.into();
                    }
                    let num =
                        |f: &str, d: u64| a.value(f).and_then(|s| s.parse().ok()).unwrap_or(d);
                    let out = a.value("--out").unwrap_or_else(|| "/tmp/ab-test".into());
                    ab::run(
                        cfg,
                        &v,
                        num("--settle", 3),
                        num("--seconds", 4),
                        std::path::Path::new(&out),
                    )
                    .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()))
                }
                Err(e) => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, e)),
            }
        }
        #[cfg(all(feature = "sigmastar", feature = "lab"))]
        "hw-test" => {
            let mut cfg = recorderd::hal::sigmastar::BackendConfig::default();
            if let Some(l) = a.value("--lib") {
                cfg.lib_dir = l.into();
            }
            let flag = |f: &str| a.0.iter().any(|x| x == f);
            if flag("--no-iq") {
                cfg.front.iq_file = None;
            }
            // Fault isolation: leave out the burn-in, the JPEG channels, the microphone.
            cfg.osd = !flag("--no-osd");
            match a.value("--osd-format").map(|v| v.parse()).transpose() {
                Ok(f) => cfg.osd_format = f.unwrap_or_default(),
                Err(e) => {
                    eprintln!("recorderd hw-test: {e}");
                    return usage();
                }
            }
            cfg.front.stills = !flag("--no-jpeg");
            cfg.rear.stills = !flag("--no-jpeg");
            if flag("--venc-layout") {
                cfg.venc_layout = recorderd::nalus::LayoutMode::Verify;
            }
            let secs = a
                .value("--seconds")
                .and_then(|s| s.parse().ok())
                .unwrap_or(10);
            let out = a.value("--out").unwrap_or_else(|| "/tmp/hw-test".into());
            let osd_load = match a.value("--osd-load").map(|v| v.parse()).transpose() {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("recorderd hw-test: {e}");
                    return usage();
                }
            };
            recorderd::hal::sigmastar::hwtest::run(
                cfg,
                secs,
                std::path::Path::new(&out),
                !flag("--no-mic"),
                a.value("--rear-display")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
                osd_load,
                flag("--rgn-bench"),
            )
            .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()))
        }
        "recover" => match a.value("--sd") {
            Some(sd) => recorderd::recovery::recover_card(&PathBuf::from(sd))
                .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default())),
            None => return usage(),
        },
        "call" => call(&a),
        #[cfg(feature = "lab")]
        "live-probe" => live_probe(&a),
        "verify-log" => match a.value("--data") {
            Some(d) => {
                let data = PathBuf::from(d);
                // Read-only: without a device key the signed checkpoints are not checked.
                let key = recorderd::identity::load(&data)
                    .ok()
                    .map(|i| i.device_key.public_key());
                recorderd::activity::verify_file(&data.join("activity.jsonl"), key.as_ref()).map(
                    |v| {
                        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    },
                )
            }
            None => return usage(),
        },
        _ => return usage(),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("recorderd: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `call`: one request in framed mode (the bench client; there is no socket tool on the camera).
/// The JSON request is the argument that is not a flag or a flag's value.
fn call(a: &Args) -> std::io::Result<()> {
    use recorderd::ipc::{K_BLOB, K_REQUEST, K_RESPONSE, read_frame, write_frame};
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_owned());
    let socket = a
        .value("--socket")
        .unwrap_or_else(|| "/tmp/recorderd.sock".into());
    let out = a.value("--out");
    let req =
        a.0.iter()
            .enumerate()
            .find(|(i, x)| {
                !x.starts_with("--")
                    && (*i == 0 || !matches!(a.0[i - 1].as_str(), "--socket" | "--out"))
            })
            .map(|(_, x)| x.clone())
            .ok_or_else(|| bad("a JSON request is required"))?;
    serde_json::from_str::<serde_json::Value>(&req).map_err(|e| bad(&format!("request: {e}")))?;
    let mut s = std::os::unix::net::UnixStream::connect(&socket)?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    write_frame(&mut s, K_REQUEST, req.as_bytes())?;
    let Some((kind, payload)) = read_frame(&mut s)? else {
        return Err(bad("no response"));
    };
    if kind != K_RESPONSE {
        return Err(bad(&format!("unexpected frame kind {kind:#x}")));
    }
    println!("{}", String::from_utf8_lossy(&payload));
    let resp: serde_json::Value = serde_json::from_slice(&payload).unwrap_or_default();
    if resp
        .get("length")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
        > 0
        && let Some((K_BLOB, body)) = read_frame(&mut s)?
    {
        match out {
            Some(f) => std::fs::write(&f, &body)?,
            None => eprintln!(
                "recorderd call: {} byte body not saved (no --out)",
                body.len()
            ),
        }
    }
    Ok(())
}

/// `live-probe`: one live stream, read the way camweb reads it, for `--seconds`. Reports the
/// frames, their arrival gaps and their media-time gaps (`tfdt`), and how the stream ended.
/// A gap is an interval over `--gap-ms` (default 100: three frames at 30 fps).
///
/// One criterion that does not depend on `--gap-ms` or the frame rate: `frame_ms` is the
/// stream's frame period (its most common media-time step), `arrival_gap_ms` the 50 %, 99 %
/// and 99.9 % quantiles and the longest of the intervals between two frames' arrivals, and
/// `gaps_over_2_frames` / `gaps_over_3_frames` count the intervals longer than two and three
/// frame periods. The intervals are counted in 0.1 ms steps up to 1 s (40 kB, however long
/// the run): a quantile is its step's upper edge. It reads recorderd's socket on the camera:
/// what the hub delivers, not what the Wi-Fi link then does with it.
#[cfg(feature = "lab")]
fn live_probe(a: &Args) -> std::io::Result<()> {
    use recorderd::ipc::{K_REQUEST, K_RESPONSE, read_frame, write_frame};
    use std::time::{Duration, Instant};
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_owned());
    let socket = a
        .value("--socket")
        .unwrap_or_else(|| "/tmp/recorderd.sock".into());
    let camera = a.value("--camera").unwrap_or_else(|| "front".into());
    let seconds: f64 = a
        .value("--seconds")
        .and_then(|s| s.parse().ok())
        .unwrap_or(30.0);
    let gap_ms: f64 = a
        .value("--gap-ms")
        .and_then(|s| s.parse().ok())
        .unwrap_or(100.0);
    let mut s = std::os::unix::net::UnixStream::connect(&socket)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let req = serde_json::json!({"op": "live", "camera": camera}).to_string();
    write_frame(&mut s, K_REQUEST, req.as_bytes())?;
    match read_frame(&mut s)? {
        Some((K_RESPONSE, p)) => {
            let v: serde_json::Value = serde_json::from_slice(&p).unwrap_or_default();
            if v.get("error").is_some() || v.get("ok") == Some(&serde_json::Value::Bool(false)) {
                return Err(bad(&format!(
                    "live refused: {}",
                    String::from_utf8_lossy(&p)
                )));
            }
        }
        _ => return Err(bad("no response")),
    }
    // baseMediaDecodeTime of a moof (timescale 90 000).
    fn tfdt(p: &[u8]) -> Option<u64> {
        let i = p.windows(4).position(|w| w == b"tfdt")?;
        let v = *p.get(i + 4)?;
        let b = p.get(i + 8..)?;
        Some(if v == 1 {
            u64::from_be_bytes(b.get(..8)?.try_into().ok()?)
        } else {
            u64::from(u32::from_be_bytes(b.get(..4)?.try_into().ok()?))
        })
    }
    let start = Instant::now();
    let (mut frames, mut keys, mut bytes) = (0u64, 0u64, 0u64);
    let (mut last_at, mut last_dt): (Option<Instant>, Option<u64>) = (None, None);
    let (mut gaps, mut max_gap, mut media_gaps, mut max_media_gap) = (0u64, 0f64, 0u64, 0f64);
    let mut worst: Vec<(f64, f64)> = Vec::new();
    // The arrival intervals in 0.1 ms steps (the last one: 1 s and over), and how often each
    // media-time step (90 kHz) came.
    const STEPS_PER_MS: f64 = 10.0;
    let mut arrivals = vec![0u32; 10_001];
    let mut steps: Vec<(u64, u32)> = Vec::new();
    let mut end = "time".to_owned();
    while start.elapsed().as_secs_f64() < seconds {
        let Some((kind, p)) = read_frame(&mut s)? else {
            end = "closed".into();
            break;
        };
        match kind {
            3 | 5 => {
                let now = Instant::now();
                frames += 1;
                keys += u64::from(kind == 5);
                bytes += p.len() as u64;
                if let Some(t) = last_at {
                    let ms = now.duration_since(t).as_secs_f64() * 1000.0;
                    if ms > gap_ms {
                        gaps += 1;
                        worst.push((start.elapsed().as_secs_f64(), ms));
                    }
                    max_gap = max_gap.max(ms);
                    let step = ((ms * STEPS_PER_MS) as usize).min(arrivals.len() - 1);
                    arrivals[step] += 1;
                }
                last_at = Some(now);
                if let Some(dt) = tfdt(&p) {
                    if let Some(prev) = last_dt {
                        let step = dt.saturating_sub(prev);
                        match steps.iter().position(|s| s.0 == step) {
                            Some(i) => steps[i].1 += 1,
                            None if steps.len() < 4096 => steps.push((step, 1)),
                            None => {}
                        }
                        let ms = dt.saturating_sub(prev) as f64 / 90.0;
                        if ms > gap_ms {
                            media_gaps += 1;
                        }
                        max_media_gap = max_media_gap.max(ms);
                    }
                    last_dt = Some(dt);
                }
            }
            4 => {
                end = format!("error: {}", String::from_utf8_lossy(&p));
                break;
            }
            _ => {}
        }
    }
    let el = start.elapsed().as_secs_f64();
    worst.sort_by(|x, y| y.1.total_cmp(&x.1));
    worst.truncate(10);
    // The frame period: the media-time step most frames have (a hole or a lowered frame
    // rate for part of the run does not move it).
    let frame_ms = steps
        .iter()
        .max_by_key(|s| s.1)
        .map_or(0.0, |s| s.0 as f64 / 90.0);
    let tenth = |ms: f64| (ms * 10.0).round() / 10.0;
    let intervals: u64 = arrivals.iter().map(|n| u64::from(*n)).sum();
    let quantile = |q: f64| {
        let rank = ((q * intervals as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (step, n) in arrivals.iter().enumerate() {
            seen += u64::from(*n);
            if seen >= rank {
                return tenth(((step + 1) as f64 / STEPS_PER_MS).min(max_gap));
            }
        }
        0.0
    };
    let over = |periods: f64| -> u64 {
        if frame_ms <= 0.0 {
            return 0;
        }
        let from = ((periods * frame_ms * STEPS_PER_MS).ceil() as usize).min(arrivals.len());
        arrivals[from..].iter().map(|n| u64::from(*n)).sum()
    };
    println!(
        "{}",
        serde_json::json!({
            "camera": camera, "seconds": (el * 10.0).round() / 10.0, "frames": frames,
            "fps": ((frames as f64 / el) * 100.0).round() / 100.0, "key_frames": keys,
            "kbit_s": (bytes as f64 * 8.0 / el / 1000.0).round(),
            "arrival_gaps": gaps, "max_arrival_gap_ms": max_gap.round(),
            "frame_ms": tenth(frame_ms),
            "arrival_gap_ms": {
                "p50": quantile(0.5), "p99": quantile(0.99), "p999": quantile(0.999),
                "max": tenth(max_gap),
            },
            "gaps_over_2_frames": over(2.0), "gaps_over_3_frames": over(3.0),
            "media_gaps": media_gaps, "max_media_gap_ms": max_media_gap.round(),
            "worst_arrival_gaps_at_s_ms": worst.iter()
                .map(|(t, ms)| [(t * 10.0).round() / 10.0, ms.round()]).collect::<Vec<_>>(),
            "end": end,
        })
    );
    Ok(())
}

#[cfg(feature = "lab")]
fn sim(a: &Args) -> std::io::Result<()> {
    use recorderd::hal::PmuEvent;
    use recorderd::ipc::{Ctx, Server, StillCache};
    use recorderd::runner::{SimOptions, queue, run_merged};
    use recorderd::simulation::{SimAudio, SimSpec, build};
    use std::time::Instant;
    let (Some(sd), Some(data)) = (a.value("--sd"), a.value("--data")) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "--sd and --data are required",
        ));
    };
    let media = a
        .value("--media")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("recorderd-sim-media"));
    let seconds: u64 = a
        .value("--seconds")
        .and_then(|s| s.parse().ok())
        .unwrap_or(150);
    let mut spec = SimSpec::small(&media, seconds);
    spec.audio = match a.value("--audio").as_deref() {
        Some("pcm") => SimAudio::Pcm,
        Some("none") => SimAudio::None,
        _ => SimAudio::Aac,
    };
    if let Some(w) = a.writeback()? {
        spec.writeback = w;
    }
    if let Some(mb) = a.value("--capacity-mb").and_then(|s| s.parse::<u64>().ok()) {
        spec.capacity = mb << 20;
    }
    for imp in a.values("--impact") {
        if let Some((t, g)) = imp.split_once(':')
            && let (Ok(t), Ok(g)) = (t.parse::<f64>(), g.parse::<f32>())
        {
            spec.impacts.push(((t * 1e6) as u64, g));
        }
    }
    // The simulated clock's start: `now` makes clip names follow the host's clock, so a
    // camweb and perfd on the same host (the app's host tests) see the clips being recorded.
    match a.value("--start-utc").as_deref() {
        None => {}
        Some("now") => {
            spec.start_utc_s = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(spec.start_utc_s, |d| d.as_secs() as i64);
        }
        Some(s) => match s.parse::<i64>() {
            Ok(v) => spec.start_utc_s = v,
            Err(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "--start-utc takes now or seconds since 1970",
                ));
            }
        },
    }
    if let Some(t) = a.value("--power-loss").and_then(|s| s.parse::<f64>().ok()) {
        spec.pmu
            .push(((t * 1e6) as u64, PmuEvent::PowerLossWarning));
    }
    let speed = a.value("--speed").and_then(|s| s.parse().ok());
    let wall = Instant::now();
    let mut env = build(&spec, &PathBuf::from(&sd), &PathBuf::from(&data))?;
    let (tx, rx) = queue();
    if let Some(p) = a.value("--powerd") {
        let clock: std::sync::Arc<dyn recorderd::hal::Clock> = env.clock.clone();
        recorderd::powerd::spawn(PathBuf::from(p), tx.clone(), clock);
    }
    let _server = match a.value("--socket") {
        Some(path) => {
            let stills = std::sync::Arc::new(StillCache::new(
                env.engine.jpeg(),
                env.engine.clock(),
                env.engine.shared.clone(),
            ));
            Some(Server::start(
                &PathBuf::from(path),
                Ctx {
                    tx,
                    bus: env.engine.bus.clone(),
                    live: env.engine.live.clone(),
                    stills,
                    lab_stall: None,
                    lab_tune: None,
                },
            )?)
        }
        None => {
            drop(tx);
            None
        }
    };
    let before = recorderd::sys::usage();
    let t0 = Instant::now();
    run_merged(
        &mut env.engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            speed,
            ..SimOptions::default()
        },
    )?;
    env.engine.shutdown();
    let after = recorderd::sys::usage();
    let run_s = t0.elapsed().as_secs_f64();
    let cpu = (after.user_s - before.user_s) + (after.sys_s - before.sys_s);
    let report = serde_json::json!({
        "simulated_s": seconds,
        "wall_s": (wall.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "engine_wall_s": (run_s * 100.0).round() / 100.0,
        "engine_cpu_s": (cpu * 100.0).round() / 100.0,
        "cpu_per_simulated_s_pct": (cpu / seconds as f64 * 1e4).round() / 100.0,
        "max_rss_mib": (after.max_rss_bytes as f64 / 1048576.0 * 10.0).round() / 10.0,
        "counters": env.engine.counters,
        "manifests_signed": env.engine.manifests_signed(),
        "status": env.engine.status(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );
    Ok(())
}

#[cfg(feature = "sigmastar")]
mod camera {
    //! `recorderd run`: the engine on the SigmaStar backend.

    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use recorderd::engine::{Config, Engine, default_writer};
    use recorderd::hal::devices;
    use recorderd::hal::sigmastar::{AiSource, Backend, BackendConfig, audio};
    use recorderd::hal::sim::SystemClock;
    use recorderd::hal::{AudioSource, Clock, GpsPort, MotionSensor};
    use recorderd::ipc::{Ctx, Server, StillCache};
    use recorderd::runner::{Sources, queue, run_threads, start_media_feeds};
    use recorderd::storage::CardStorage;

    use super::Args;

    pub fn run(a: &Args) -> std::io::Result<()> {
        eprintln!(
            "recorderd: started at uptime {} s",
            recorderd::sys::uptime()
        );
        let sd = PathBuf::from(a.value("--sd").unwrap_or_else(|| "/mnt/mmc".into()));
        let data = PathBuf::from(a.value("--data").unwrap_or_else(|| "/data".into()));
        let seconds: Option<u64> = a.value("--seconds").and_then(|s| s.parse().ok());
        std::fs::create_dir_all(&sd)?;
        std::fs::create_dir_all(&data)?;
        // Bench only: restarts of a camera's chain on a schedule (README "Forced restarts").
        // Read before the cameras come up, so a schedule that does not parse starts nothing.
        let mut lab_restarts = Vec::new();
        for (opt, thread, stream) in [
            (
                "--lab-restart-front",
                "lab-restart-f",
                recorderd::hal::StreamId::FRONT_MAIN,
            ),
            (
                "--lab-restart-rear",
                "lab-restart-r",
                recorderd::hal::StreamId::REAR_MAIN,
            ),
        ] {
            if let Some(v) = a.value(opt) {
                let schedule = recorderd::labrestart::Schedule::parse(&v).map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{opt} {e}"))
                })?;
                lab_restarts.push((opt, thread, stream, schedule));
            }
        }
        // Bench only: card stalls on request (README "Card stall on request"). Read here
        // too: a value that does not parse must end the start before the cameras are up,
        // not after it, where nothing would stop them again.
        let lab_stall_at = match a.value("--lab-card-stall") {
            Some(v) => {
                let at = recorderd::storage::parse_lab_stalls(&v)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
                Some((v, at))
            }
            None => None,
        };
        // Who paces the write-back (README "Write-back paced by the card writer"). Read
        // before the bring-up, like the options above: a value that does not parse starts
        // nothing. Without the option the kernel does, as before the option existed: only
        // a launcher that passes it has set the dirty limits the pacing is meant for.
        let asked = a.writeback()?;
        let writeback = recorderd::writer::Writeback::for_run(asked);
        // The card writer's budget: the one that goes with the write-back, or
        // `--writer-mb` (`writer_mb=` in /data/recorder, for a comparison).
        let writer_bytes = match a.value("--writer-mb") {
            Some(v) => recorderd::writer::parse_writer_mb(&v).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("--writer-mb: `{v}` is not a whole number from 16 to 64"),
                )
            })?,
            None if a.0.iter().any(|x| x == "--writer-mb") => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "--writer-mb needs a whole number from 16 to 64",
                ));
            }
            None => writeback.writer_bytes(),
        };
        eprintln!(
            "recorderd: write-back {}{}; the card writer's queue holds {} MiB",
            writeback.name(),
            match (writeback, asked) {
                (recorderd::writer::Writeback::Paced, _) => format!(
                    ": the card writer waits for the card every {} KiB",
                    recorderd::writer::SLICE_BYTES >> 10
                ),
                (recorderd::writer::Writeback::Kernel, Some(_)) =>
                    ": left to the kernel's dirty limits (--writeback kernel)".into(),
                (recorderd::writer::Writeback::Kernel, None) =>
                    ": left to the kernel's dirty limits (no --writeback: started as before the option)"
                        .into(),
            },
            writer_bytes >> 20
        );
        // How the feeds copy out of the encoders' rings (README "Cached ring read"). Read
        // before the bring-up too. Without the option the cached read.
        let asked_read = a.venc_read()?;
        let venc_read = recorderd::hal::RingRead::for_run(asked_read);
        eprintln!(
            "recorderd: ring read {}: {}{}",
            venc_read.name(),
            match venc_read {
                recorderd::hal::RingRead::Cached =>
                    "packs are copied through a cached mapping, their cache lines dropped \
                     before and after",
                recorderd::hal::RingRead::Direct =>
                    "packs are copied from the mapping the encoder hands out, which is not cached",
                recorderd::hal::RingRead::Verify =>
                    "packs are copied through a cached mapping and compared with the direct \
                     read; this costs both copies",
            },
            if asked_read.is_some() {
                ""
            } else {
                " (no --venc-read)"
            }
        );
        // How they find the NAL units in it (README "NAL units without a scan").
        let asked_layout = a.venc_layout()?;
        let venc_layout = asked_layout.unwrap_or_default();
        eprintln!(
            "recorderd: NAL layout {}: {}{}",
            venc_layout.name(),
            match venc_layout {
                recorderd::nalus::LayoutMode::Trust =>
                    "from the packs, checked by a scan of the first access units and of some \
                     after them",
                recorderd::nalus::LayoutMode::Scan => "every byte is searched for start codes",
                recorderd::nalus::LayoutMode::Verify =>
                    "every byte is searched, and compared with what the packs say",
            },
            if asked_layout.is_some() {
                ""
            } else {
                " (no --venc-layout)"
            }
        );
        // How the main files get to the card. Before the encoder feeds and the card writer are
        // made, which take the stage as they find it. Without the module: as ever.
        if a.card_io_direct()? {
            use recorderd::stage;
            match stage::open() {
                Ok(s) => {
                    eprintln!("recorderd: card io direct: {}", s.json());
                    stage::install(s);
                }
                Err(e) => eprintln!("recorderd: card io cached: no direct writes: {e}"),
            }
        } else {
            eprintln!("recorderd: card io cached");
        }
        // The switches of the CPU work, before anything reads them.
        eprintln!("{}", a.tune(&recorderd::tune::TUNE));
        // The preflight line (the card's mount and scheduler, the CPU clock, the write-back
        // limits, a statvfs at the start), read on its own thread while the cameras come up.
        let mut preflight = recorderd::preflight::Preflight::start(&sd, writeback);
        // The sensor mode is fixed at bring-up (`front_mode` applies on restart); everything
        // else the engine pushes live right after opening (EncoderControl::tune).
        let mut settings = recorderd::settings::Settings::load(&data.join("recorderd.json"))?;
        // Bench only: a sensor mode the settings do not offer (1080p60 while R11 is open).
        if let Some(m) = a.value("--lab-front-mode") {
            eprintln!("recorderd: --lab-front-mode {m}");
            settings.front_mode = m;
        }
        let mut bcfg = BackendConfig {
            front: recorderd::hal::sigmastar::FrontConfig::for_mode(&settings.front_mode),
            venc_read,
            venc_layout,
            ..BackendConfig::default()
        };
        bcfg.front.mirror = settings.front_mirror;
        bcfg.front.flip = settings.front_flip;
        // The temporal noise filter is set only here, at bring-up: changing it on the running
        // VPE channel re-initialised the ISP and stalled the front (README "Picture quality").
        bcfg.front.nr3d =
            recorderd::hal::sigmastar::nr3d_level(settings.picture().denoise_temporal);
        bcfg.rear.mirror = settings.rear_mirror;
        // Encoders start at the owner's rates, so opening the engine re-sends none.
        recorderd::hal::sigmastar::start_tuned(&mut bcfg, &settings.tuning());
        if let Some(l) = a.value("--lib") {
            bcfg.lib_dir = l.into();
        }
        // --no-osd: no MI_RGN call at all, whatever the burn-in settings (CAMERA-ISSUES R8:
        // regions in a boot where cardv ran and was stopped crashed the kernel).
        if a.0.iter().any(|x| x == "--no-osd") {
            bcfg.osd = false;
            eprintln!("recorderd: --no-osd: no burn-in, MI_RGN unused");
        }
        // The performance card follows perfd's live feed there (`none`: no card).
        if let Some(p) = a.value("--perfd-socket") {
            bcfg.perfd_socket = (p != "none").then(|| p.into());
        }
        // --osd-format i8|i4|i4hi: the stamps and the card through a palette, fewer bytes to
        // MI_RGN (README "Burn-in", the budget).
        if let Some(f) = a.value("--osd-format") {
            bcfg.osd_format = f
                .parse()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        }
        // --display: the panel's video layer (G2), for a recorder switch boot where no cardv
        // drives the screen (dtt-recorderd passes it). Bench runs leave the display alone.
        bcfg.display = a.0.iter().any(|x| x == "--display");
        // --display-rear: the rear full screen (`video rear`), opt-in until the camera shows the
        // rear preview never stalls the panel (RECORDERD-VALIDATION V8r; dtt-recorderd passes it
        // for `display_rear=on` in /data/recorder).
        bcfg.display_rear = bcfg.display && a.0.iter().any(|x| x == "--display-rear");
        if bcfg.display_rear {
            eprintln!("recorderd: --display-rear: rear preview on VDISP channel 16");
        }
        recorderd::sys::install_stop_signals();
        // Card recovery is not on the path to the first frame: the engine takes a snapshot of
        // the card (directory listings only) and repairs the clips a cut can have left open on
        // a thread while recording (README "Card recovery"; it cost 1.4–6.8 s here before).
        // The system clock holds UTC; a large GPS step writes the RTC too (CONTRACTS "Camera
        // clock").
        let rtc = PathBuf::from(
            a.value("--rtc")
                .unwrap_or_else(|| recorderd::sys::RTC.into()),
        );
        let clock: Arc<SystemClock> = Arc::new(SystemClock::with_rtc(rtc.clone()));
        let t0 = Instant::now();
        let backend = Backend::start(bcfg, clock.as_ref())?;
        let bringup_ms = t0.elapsed().as_millis();
        // The media drivers' kernel threads exist now: the preflight reads their priorities.
        preflight.pipelines_up();
        // The encoders are drained from their first frame: the feeds queue media while the
        // rest starts (up to runner::QUEUE_BYTES).
        let (tx, rx) = queue();
        let video = backend.video_sources();
        let streams = video.iter().map(|v| v.info()).collect();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        // The backend synced the encoders' time base to this clock: the feeds measure the
        // capture latency against it.
        recorderd::runner::set_capture_clock(dyn_clock.clone());
        // Live view is published by the feeds, so its hub is made here, before the engine:
        // a viewer's picture does not wait for anything the engine does.
        let live = Arc::new(recorderd::live::LiveHub::new());
        start_media_feeds(video, None, &tx, Some(&live));
        let fps = f64::from(backend.config().front.main.fps);
        // Rear presence (CAMERA-ISSUES R19): the decoder's status every 500 ms, queued from
        // the bring-up on like the media, so the first read comes before the first rear frames.
        if let Err(e) = recorderd::presence::spawn_poller(
            Box::new(backend.rear_signal()),
            tx.clone(),
            dyn_clock.clone(),
            &recorderd::sys::STOP,
        ) {
            eprintln!("recorderd: rear presence thread: {e} (the rear records whatever it shows)");
        }
        let t_mic = Instant::now();
        // The microphone, started by the backend before the video (CAMERA-ISSUES R9): a
        // failure records without sound (the `audio` setting still decides whether a started
        // microphone is recorded).
        let mic = match backend
            .mic
            .clone()
            .unwrap_or_else(|| Err("not started".to_owned()))
        {
            Ok(()) => Some(AiSource::new(
                backend.api(),
                dyn_clock.clone(),
                &recorderd::sys::STOP,
            )),
            Err(e) => {
                eprintln!("recorderd: microphone: {e} (recording without sound)");
                None
            }
        };
        let audio_cfg = mic.as_ref().map(AudioSource::config);
        start_media_feeds(
            Vec::new(),
            mic.map(|m| Box::new(m) as Box<dyn AudioSource>),
            &tx,
            None,
        );
        let cfg = Config {
            sd_root: sd.clone(),
            data_dir: data,
            writer: default_writer(fps),
            streams,
            audio: audio_cfg,
            background_recovery: true,
            // Card I/O off the engine thread (CAMERA-ISSUES R20).
            writer_thread: true,
            writer_bytes,
            writeback,
            hasher: Default::default(),
            live,
        };
        let mic_ms = t_mic.elapsed().as_millis();
        // Bench only: card stalls on request (parsed before the bring-up, above). `on`: when
        // the socket asks (`lab_card_stall`); `MS@S,…`: also by themselves, S seconds from here.
        let lab_stall = lab_stall_at.map(|(v, at)| {
            eprintln!(
                "recorderd: --lab-card-stall {v}: the card writer stalls on request (bench only)"
            );
            (Arc::new(recorderd::storage::LabStall::default()), at)
        });
        let t_open = Instant::now();
        let mut card = CardStorage::new(&sd);
        if let Some(mb) = a.value("--sd-quota-mb").and_then(|s| s.parse::<u64>().ok()) {
            card = card.with_quota(mb << 20);
        }
        if let Some((stall, _)) = &lab_stall {
            card = card.with_lab_stall(stall.clone());
        }
        let mut engine = Engine::open(
            cfg,
            Arc::new(card),
            dyn_clock.clone(),
            Box::new(backend.jpeg()),
            Box::new(backend.control()),
        )?;
        if let Some(v) = backend.video_out() {
            engine.set_video_out(v);
        }
        engine.set_preflight(preflight.report());
        // The zone camweb keeps (clip names, burn-in); recorderd-state.json's copy otherwise.
        engine.set_zone_file(PathBuf::from(
            a.value("--zone-file")
                .unwrap_or_else(|| dtt_core::clock::ZONE_FILE.into()),
        ));
        // --ready-file: the supervisor's "recording" gate (os/board/a800s/recorder-services).
        if let Some(p) = a.value("--ready-file") {
            let _ = std::fs::remove_file(&p);
            engine.set_ready_file(PathBuf::from(p));
        }
        let open_ms = t_open.elapsed().as_millis();
        let t_rest = Instant::now();
        // GPS: the mux on the UART (also serving perfd), recorderd one of its clients.
        let gps_socket = PathBuf::from(
            a.value("--gps-socket")
                .unwrap_or_else(|| "/tmp/gps.sock".into()),
        );
        let gps_uart = a.value("--gps").unwrap_or_else(|| "/dev/ttyS3".into());
        let gps: Option<Box<dyn GpsPort>> = if gps_uart == "none" {
            None
        } else {
            if let Err(e) = devices::start_gps_mux(
                std::path::Path::new(&gps_uart),
                &gps_socket,
                &recorderd::sys::STOP,
            ) {
                // Another mux may still serve the socket; the client below uses it if so.
                eprintln!(
                    "recorderd: GPS mux on {gps_uart} not started: {e} (GPS only if a mux serves {})",
                    gps_socket.display()
                );
            }
            // 5 Hz: the stamp shows the speed of every fix, and at 2 Hz it was seen to lag behind
            // the car (drive of 24 Dec 2026). The drive log keeps one fix a second. Performance mode
            // holds its own 10 Hz lease while it is in use, and every client then gets 10 Hz.
            let hz = a
                .value("--gps-hz")
                .and_then(|s| s.parse().ok())
                .filter(|h| [2, 5, 10].contains(h))
                .unwrap_or(5);
            Some(Box::new(devices::GpsSocket::new(
                &gps_socket,
                hz,
                dyn_clock.clone(),
                &recorderd::sys::STOP,
            )))
        };
        let gsensor = a.value("--gsensor").unwrap_or_else(|| "/dev/i2c-2".into());
        let motion: Option<Box<dyn MotionSensor>> = if gsensor == "none" {
            None
        } else {
            match devices::Mc3413::open(&gsensor, dyn_clock.clone(), &recorderd::sys::STOP) {
                Ok(m) => Some(Box::new(m)),
                Err(e) => {
                    eprintln!("recorderd: G-sensor {gsensor}: {e} (no impact detection)");
                    None
                }
            }
        };
        if let Some(p) = a.value("--powerd") {
            recorderd::powerd::spawn(PathBuf::from(p), tx.clone(), dyn_clock.clone());
        }
        // G8: a card mounted or unmounted while running (the mdev hook in a switch boot).
        {
            let (tx, clock, sd) = (tx.clone(), dyn_clock.clone(), sd.clone());
            std::thread::Builder::new()
                .name("card-watch".into())
                .spawn(move || {
                    use recorderd::hal::Storage as _;
                    let card = CardStorage::new(&sd);
                    recorderd::storage::watch_card(
                        || card.mounted(),
                        |e| {
                            eprintln!("recorderd: card {e:?}");
                            let event = recorderd::engine::Input::Pmu(clock.mono_us(), e);
                            recorderd::runner::send_now(&tx, event)
                        },
                        &recorderd::sys::STOP,
                        Duration::from_secs(1),
                    );
                })?;
        }
        let socket = a
            .value("--socket")
            .unwrap_or_else(|| "/tmp/recorderd.sock".into());
        let stills = Arc::new(StillCache::new(
            engine.jpeg(),
            engine.clock(),
            engine.shared.clone(),
        ));
        let _server = Server::start(
            &PathBuf::from(&socket),
            Ctx {
                tx: tx.clone(),
                bus: engine.bus.clone(),
                live: engine.live.clone(),
                stills,
                lab_stall: lab_stall.as_ref().map(|(s, _)| s.clone()),
                lab_tune: lab_stall.is_some().then_some(&recorderd::tune::TUNE),
            },
        )?;
        if let Some(g) = a.value("--socket-group") {
            recorderd::ipc::share_socket(&PathBuf::from(&socket), &g)
                .map_err(|e| std::io::Error::other(format!("socket group {g}: {e}")))?;
        }
        // --audio-socket: the speaker for other services (speedcamd; G3). A speaker that does
        // not open answers `unavailable`; nothing here stops recording.
        if let Some(p) = a.value("--audio-socket") {
            let speaker = match recorderd::hal::sigmastar::sound::Ao::open(backend.api())
                .and_then(|ao| recorderd::speaker::Speaker::start(Box::new(ao)))
            {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("recorderd: speaker: {e} (the audio socket answers unavailable)");
                    None
                }
            };
            // recorderd's own prompts (rear_lost, rear_back) go to the same speaker.
            if let Some(sp) = &speaker {
                let shared = engine.shared.clone();
                engine.set_prompter(Box::new(recorderd::speaker::PackPrompter::new(
                    sp.clone(),
                    recorderd::speaker::default_packs(),
                    move || shared.speaker_volume.load(Ordering::Relaxed),
                )));
            }
            let shared = engine.shared.clone();
            if let Err(e) = recorderd::speaker::serve(
                &PathBuf::from(&p),
                a.value("--audio-socket-group").as_deref(),
                speaker,
                move || shared.speaker_volume.load(Ordering::Relaxed),
            ) {
                eprintln!("recorderd: audio socket {p}: {e} (no sounds for other services)");
            }
        }
        if let Some(s) = seconds {
            std::thread::Builder::new()
                .name("run-seconds".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs(s));
                    recorderd::sys::STOP.store(true, Ordering::SeqCst);
                    recorderd::bell::ring_engine();
                })
                .expect("thread");
        }
        // Bench only: restart a camera's chain S seconds from here, then COUNT - 1 more
        // times EVERY seconds apart, as the liveness check does after a fault
        // (CAMERA-ISSUES R14: the picture after a restart; that the feed threads read the
        // new channel). Each restart logs how long it took and when frames came again.
        //
        // The threads are not joined at the stop, so a restart holds this lock, and the stop
        // takes it before it stops the backend and never gives it back: no restart runs
        // while the chains are torn down, and none begins after.
        let restart_gate = Arc::new(std::sync::Mutex::new(()));
        for (opt, thread, stream, schedule) in lab_restarts {
            eprintln!(
                "recorderd: {opt}: {} restart(s) of the {} camera, the first in {} s, every {} s (bench only)",
                schedule.count,
                stream.camera.api_name(),
                schedule.first_s,
                schedule.every_s
            );
            let mut control = backend.control();
            let gate = restart_gate.clone();
            std::thread::Builder::new()
                .name(thread.into())
                .spawn(move || {
                    use recorderd::hal::EncoderControl as _;
                    let feed = &recorderd::ledger::FEEDS[recorderd::pipeline::slot(stream)];
                    recorderd::labrestart::run(
                        opt,
                        schedule,
                        || {
                            let _held = gate.lock().unwrap_or_else(|e| e.into_inner());
                            control.restart(stream)
                        },
                        || feed.flow().1,
                        Duration::from_millis(recorderd::labrestart::RESUME_MS),
                        &recorderd::sys::STOP,
                    );
                })
                .expect("thread");
        }
        // Bench only: the stalls `--lab-card-stall MS@S,…` listed, each S seconds from here.
        if let Some((stall, at)) = lab_stall.filter(|(_, at)| !at.is_empty()) {
            std::thread::Builder::new()
                .name("lab-stall".into())
                .spawn(move || {
                    let t0 = Instant::now();
                    for (ms, s) in at {
                        std::thread::sleep(Duration::from_secs(s).saturating_sub(t0.elapsed()));
                        eprintln!(
                            "recorderd: lab card stall: the card writer holds its next write for {ms} ms"
                        );
                        let _ = stall.arm(ms);
                    }
                })
                .expect("thread");
        }
        eprintln!(
            "recorderd: recording at uptime {} s (bring-up {bringup_ms} ms, microphone {mic_ms} ms, engine {open_ms} ms, devices and socket {} ms; media queued from the bring-up on)",
            recorderd::sys::uptime(),
            t_rest.elapsed().as_millis()
        );
        let before = recorderd::sys::usage();
        let run0 = Instant::now();
        run_threads(
            &mut engine,
            dyn_clock,
            Sources {
                gps,
                motion,
                ..Sources::default()
            },
            tx,
            rx,
            &recorderd::sys::STOP,
        );
        engine.shutdown();
        let after = recorderd::sys::usage();
        let run_s = run0.elapsed().as_secs_f64();
        let cpu = (after.user_s - before.user_s) + (after.sys_s - before.sys_s);
        let report = serde_json::json!({
            "bringup_ms": bringup_ms,
            "run_s": (run_s * 100.0).round() / 100.0,
            "cpu_pct_of_one_core": (cpu / run_s.max(0.001) * 1e4).round() / 100.0,
            "max_rss_mib": (after.max_rss_bytes as f64 / 1048576.0 * 10.0).round() / 10.0,
            "dropped_aus": recorderd::runner::DROPPED.load(Ordering::Relaxed),
            "pipeline": engine.pipeline_detail(),
            "rear_error": backend.rear_error.lock().ok().and_then(|e| e.clone()),
            "iq_load": format!("{:?}", backend.iq.lock().ok().and_then(|i| i.clone())),
            "counters": engine.counters,
            "status": engine.status(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        // A forced restart that is under way ends first, and none begins from here on (the
        // lock is kept until the process ends).
        let _no_restart = restart_gate.lock().unwrap_or_else(|e| e.into_inner());
        audio::stop(backend.api());
        backend.stop();
        // Nothing records any more: the RTC takes the time phone or GPS set (CONTRACTS).
        if let Err(e) = recorderd::sys::save_clock(&rtc) {
            eprintln!("recorderd: RTC {}: {e}", rtc.display());
        }
        // Feeder threads still sit in poll on encoder descriptors that are gone; leave now.
        std::process::exit(0)
    }
}

#[cfg(test)]
mod tests {
    use super::Args;
    use recorderd::writer::Writeback;

    fn args(a: &[&str]) -> Args {
        Args(a.iter().map(|s| (*s).to_owned()).collect())
    }

    /// `--writeback` takes `paced` or `kernel`. Without it nothing is asked for: a
    /// simulation paces, and `run` leaves the write-back to the kernel, as a launcher from
    /// before the option expects of it. Anything else is an error and starts nothing, so a
    /// comparison run never records with a setting it did not ask for.
    #[test]
    fn the_write_back_option_takes_two_values_and_refuses_the_rest() {
        let none = args(&["run", "--sd", "/mnt/mmc"]);
        assert_eq!(none.writeback().unwrap(), None);
        assert_eq!(
            Writeback::for_run(none.writeback().unwrap()),
            Writeback::Kernel
        );
        let paced = args(&["run", "--writeback", "paced", "--sd", "/mnt/mmc"]);
        assert_eq!(paced.writeback().unwrap(), Some(Writeback::Paced));
        assert_eq!(
            Writeback::for_run(paced.writeback().unwrap()),
            Writeback::Paced
        );
        let kernel = args(&["run", "--sd", "/mnt/mmc", "--writeback", "kernel"]);
        assert_eq!(kernel.writeback().unwrap(), Some(Writeback::Kernel));
        for bad in [
            &["run", "--writeback", "on"][..],
            &["run", "--writeback", "Kernel"],
            &["run", "--writeback", ""],
            &["run", "--writeback", "--sd", "/mnt/mmc"],
            &["run", "--writeback"],
        ] {
            let e = args(bad).writeback().unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    /// `--venc-read` takes `cached`, `direct` or `verify`. Without it `run` reads the direct
    /// way: the cached read is not the default before it has passed on the camera
    /// (RECORDERD-VALIDATION V26). Anything else is an error and starts nothing, so a
    /// comparison on the camera never measures a read it did not ask for.
    #[test]
    fn the_ring_read_option_takes_three_values_and_refuses_the_rest() {
        use recorderd::hal::RingRead;
        let none = args(&["run", "--sd", "/mnt/mmc"]);
        assert_eq!(none.venc_read().unwrap(), None);
        assert_eq!(RingRead::for_run(None), RingRead::Cached);
        for (value, read) in [
            ("cached", RingRead::Cached),
            ("direct", RingRead::Direct),
            ("verify", RingRead::Verify),
        ] {
            let a = args(&["run", "--venc-read", value, "--sd", "/mnt/mmc"]);
            assert_eq!(a.venc_read().unwrap(), Some(read));
            assert_eq!(RingRead::for_run(Some(read)), read);
            assert_eq!(read.name(), value);
        }
        // A source that is not told (the stills, the bench tools) reads the direct way.
        assert_eq!(RingRead::default(), RingRead::Direct);
        for bad in [
            &["run", "--venc-read", "on"][..],
            &["run", "--venc-read", "Cached"],
            &["run", "--venc-read", ""],
            &["run", "--venc-read", "--sd", "/mnt/mmc"],
            &["run", "--venc-read"],
        ] {
            let e = args(bad).venc_read().unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn card_io_takes_two_words() {
        let direct = |v: &[&str]| args(v).card_io_direct();
        assert!(!direct(&["run"]).unwrap());
        assert!(!direct(&["run", "--card-io", "cached"]).unwrap());
        assert!(direct(&["run", "--card-io", "direct", "--sd", "/mnt/mmc"]).unwrap());
        for bad in [
            &["run", "--card-io"][..],
            &["run", "--card-io", "Direct"],
            &["run", "--card-io", ""],
        ] {
            let e = direct(bad).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    /// `--venc-layout` takes `trust`, `scan` or `verify`; without it `run` trusts the packs.
    /// Anything else is an error and starts nothing.
    #[test]
    fn the_layout_option_takes_three_values_and_refuses_the_rest() {
        use recorderd::nalus::LayoutMode;
        let none = args(&["run", "--sd", "/mnt/mmc"]);
        assert_eq!(none.venc_layout().unwrap(), None);
        assert_eq!(LayoutMode::default(), LayoutMode::Trust);
        for (value, mode) in [
            ("trust", LayoutMode::Trust),
            ("scan", LayoutMode::Scan),
            ("verify", LayoutMode::Verify),
        ] {
            let a = args(&["run", "--venc-layout", value, "--sd", "/mnt/mmc"]);
            assert_eq!(a.venc_layout().unwrap(), Some(mode));
            assert_eq!(mode.name(), value);
        }
        for bad in [
            &["run", "--venc-layout", "on"][..],
            &["run", "--venc-layout", "Verify"],
            &["run", "--venc-layout", ""],
            &["run", "--venc-layout", "--sd", "/mnt/mmc"],
            &["run", "--venc-layout"],
        ] {
            let e = args(bad).venc_layout().unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    /// `--tune` sets the switches; a list that is wrong sets none of them and does not stop
    /// the start, and the log line says what holds.
    #[test]
    fn the_tune_option_sets_the_switches_or_says_why_not() {
        use recorderd::tune::{Ae, Tune};
        const DEFAULTS: &str =
            "ae=off display_fps=30 display_off_fps=30 engine_batch_ms=0 mic_idle=0 feed_batch_ms=0";
        let t = Tune::new();
        assert_eq!(
            args(&["run", "--sd", "/mnt/mmc"]).tune(&t),
            format!("recorderd: tune: {DEFAULTS} (no --tune)")
        );
        for (bad, why) in [
            (
                &["run", "--tune", "ae=pace,rear_fps=5"][..],
                "`rear_fps` is not one of",
            ),
            (&["run", "--tune", "display_fps=60"], "takes 5 to 30"),
            (&["run", "--tune", "--sd", "/mnt/mmc"], "is not KEY=VALUE"),
            (&["run", "--tune", ""], "is not KEY=VALUE"),
            (&["run", "--tune"], "needs KEY=VALUE"),
        ] {
            let line = args(bad).tune(&t);
            assert!(
                line.starts_with(&format!("recorderd: tune: {DEFAULTS} (")) && line.contains(why),
                "{bad:?}: {line}"
            );
        }
        let line = args(&["run", "--tune", "ae=pace,display_fps=15", "--sd", "/x"]).tune(&t);
        assert_eq!(
            line,
            "recorderd: tune: ae=pace display_fps=15 display_off_fps=30 engine_batch_ms=0 mic_idle=0 feed_batch_ms=0"
        );
        assert_eq!((t.ae(), t.display_fps()), (Ae::Pace, 15));
    }
}
