//! `recorderd hw-test`: a bench check of the backend without the recording engine.
//!
//! Brings up front and rear exactly as `recorderd run` does, writes every stream as raw
//! Annex-B H.265 (`<out>/<stream>.h265`) for `seconds`, and reports frames, key frames, frame
//! rate, bit rate, PTS spacing, process and system CPU, and the SoC and board temperatures.
//! At the end one still per size is taken (`still-*.jpg`). The microphone goes to `<out>/mic.pcm` (s16le, 16 kHz mono: `ffplay -f s16le -ar 16000
//! -ch_layout mono mic.pcm`). Then tears everything down. cardv must not be running.
//!
//! `--rear-display N` (RECORDERD-VALIDATION V8r, the rear full screen): the panel's video path
//! with the rear preview as `run --display --display-rear` builds it, and N front ↔ rear
//! switches spread over the run (`video rear`, then `video front`), while every stream records.
//! The report's `rear_display` has each switch's result and time, the slowest call, and the
//! display's health (stalls MI reported, the rear preview's state); the rear stream's
//! `fps_by_pts` and `max_pts_gap_ms` show whether recording felt it.
//!
//! `--osd-load worst|idle` measures the burn-in's CPU instead ([`osdload`]): the streams are
//! read and dropped (nothing written), `seconds` of quiet (no burn-in) give the baseline,
//! then the synthetic load runs, [`WARM_UP`] to settle and `seconds` measured. The report's
//! `osd_load` says what the burn-in threads (`osd`, `perf-feed`) used, user and system time
//! (their MI_RGN ioctls run in them), and how much more the kernel threads used than in the
//! quiet: all of it against the budget of 2 % of one core. A stand-in perfd (its own thread,
//! not counted) feeds the card's lap session to the real `perf-feed` thread.
//!
//! `--venc-layout` compares, for every access unit of every stream, what the encoder says of
//! the NAL units in its packs with a scan of all of it ([`crate::nalus`]), and the report's
//! `streams` have the counts as `layout`. The streams are read and dropped (nothing written).
//!
//! `--rgn-bench` first measures MI_RGN itself ([`super::rgn::Osd::bench`]): the CPU of a
//! canvas update writing nothing, a digit and the whole region, per format and size.

use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::osdload::{self, Load, Script};
use super::{Backend, BackendConfig};
use crate::hal::sim::SystemClock;
use crate::hal::{Clock as _, VideoSource as _};
use crate::nalus::{LayoutMode, LayoutStat};
use crate::sys::{TaskCpu, cpu_since, kernel_threads, threads};

/// The burn-in's budget: 2 % of one core, CPU milliseconds a second.
pub const OSD_BUDGET_MS_PER_S: f64 = 20.0;
/// The burn-in's threads ([`super::rgn::Osd`], [`crate::perfcard::spawn_feed`]).
pub const OSD_THREADS: [&str; 2] = ["osd", "perf-feed"];
/// Load before the measured window (regions made, every digit drawn once).
pub const WARM_UP: Duration = Duration::from_secs(12);
/// The stand-in perfd's socket.
const FAKE_PERFD: &str = "/tmp/dtt-osd-load.sock";

#[derive(Default, Clone)]
struct Stats {
    frames: u64,
    keys: u64,
    bytes: u64,
    first_pts: Option<u64>,
    last_pts: u64,
    max_gap_us: u64,
    first_at_ms: Option<u64>,
    layout: LayoutStat,
}

fn read_u64(path: &str) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// (total jiffies, idle jiffies) from /proc/stat.
fn cpu_jiffies() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let v: Vec<u64> = s
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
    (v.iter().sum(), idle)
}

const SOC_TEMP: &str = "/sys/class/mstar/msys/TEMP_R";
const NTC: &str = "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC";

/// Runs the bench test (`osd_load`: measure the burn-in instead, module docs).
pub fn run(
    mut cfg: BackendConfig,
    seconds: u64,
    out: &Path,
    mic: bool,
    rear_toggles: u32,
    osd_load: Option<Load>,
    rgn_bench: bool,
) -> io::Result<Value> {
    std::fs::create_dir_all(out)?;
    if rear_toggles > 0 {
        cfg.display = true;
        cfg.display_rear = true;
    }
    // The backend starts the microphone before the video (CAMERA-ISSUES R9).
    cfg.mic = mic;
    let stop_perfd = Arc::new(AtomicBool::new(false));
    if let Some(load) = osd_load {
        cfg.osd = true;
        cfg.perfd_socket = Some(FAKE_PERFD.into());
        fake_perfd(Script { load }, stop_perfd.clone())?;
    }
    let keep = osd_load.is_none() && cfg.venc_layout != LayoutMode::Verify;
    let clock = SystemClock::default();
    let t_start = Instant::now();
    let backend = Backend::start(cfg, &clock)?;
    let bringup_ms = t_start.elapsed().as_millis() as u64;
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    let mut all = Vec::new();
    for mut src in backend.venc_sources() {
        let info = src.info();
        let name = info.stream.name();
        let stats = Arc::new(Mutex::new(Stats::default()));
        all.push((name.clone(), info, stats.clone()));
        // Under --osd-load and --venc-layout the streams are dropped: minutes of 4K would
        // fill /tmp.
        let mut f = keep
            .then(|| File::create(out.join(format!("{name}.h265"))))
            .transpose()?
            .map(|f| BufWriter::with_capacity(1 << 20, f));
        let stop = stop.clone();
        let t0 = t_start;
        threads.push(std::thread::spawn(move || -> io::Result<()> {
            while !stop.load(Ordering::Relaxed) {
                let Some(au) = src.read(200)? else { continue };
                if let Some(f) = f.as_mut() {
                    f.write_all(&au.data)?;
                }
                let mut s = stats.lock().expect("stats");
                if s.first_at_ms.is_none() {
                    s.first_at_ms = Some(t0.elapsed().as_millis() as u64);
                }
                if let Some(_p) = s.first_pts
                    && au.pts_us > s.last_pts
                {
                    s.max_gap_us = s.max_gap_us.max(au.pts_us - s.last_pts);
                }
                s.first_pts.get_or_insert(au.pts_us);
                s.last_pts = au.pts_us;
                s.frames += 1;
                s.keys += u64::from(au.key);
                s.bytes += au.data.len() as u64;
                s.layout = src.ring().unwrap_or_default().layout;
            }
            f.as_mut().map_or(Ok(()), |f| f.flush())
        }));
    }
    // The microphone (its own stop flag: AiSource wants a 'static one).
    let mic_stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let mic_stats = Arc::new(Mutex::new(Stats::default()));
    let started = backend
        .mic
        .clone()
        .unwrap_or_else(|| Err("--no-mic".to_owned()));
    let mic = match started {
        Ok(()) => {
            let clock: Arc<dyn crate::hal::Clock> = Arc::new(SystemClock::default());
            let mut src = super::AiSource::new(backend.api(), clock, mic_stop);
            let mut f = BufWriter::new(File::create(out.join("mic.pcm"))?);
            let stats = mic_stats.clone();
            let t0 = t_start;
            Some(std::thread::spawn(move || -> io::Result<()> {
                use crate::hal::AudioSource as _;
                while let Some(fr) = src.next_frame()? {
                    f.write_all(&fr.data)?;
                    let mut s = stats.lock().expect("stats");
                    if s.first_at_ms.is_none() {
                        s.first_at_ms = Some(t0.elapsed().as_millis() as u64);
                    }
                    s.first_pts.get_or_insert(fr.pts_us);
                    s.last_pts = fr.pts_us;
                    s.frames += 1;
                    s.bytes += fr.data.len() as u64;
                }
                f.flush()
            }))
        }
        Err(e) => {
            eprintln!("recorderd hw-test: microphone: {e}");
            None
        }
    };
    // The front ↔ rear switches, spread over the run.
    let toggler = backend
        .display
        .clone()
        .filter(|_| rear_toggles > 0)
        .map(|d| {
            let stop = stop.clone();
            // Within 90 % of the window, so every switch is made before the streams stop.
            let period =
                Duration::from_millis((seconds * 900 / (2 * u64::from(rear_toggles))).max(200));
            std::thread::spawn(move || {
                use crate::hal::VideoLayout;
                let mut ok = 0u32;
                let mut failed = Vec::new();
                let mut slowest_ms = 0u128;
                let mut done = 0u32;
                'outer: while done < rear_toggles {
                    for l in [VideoLayout::Rear, VideoLayout::Front] {
                        if stop.load(Ordering::Relaxed) {
                            break 'outer;
                        }
                        let t = Instant::now();
                        let r = d.lock().expect("display").show(l);
                        slowest_ms = slowest_ms.max(t.elapsed().as_millis());
                        match r {
                            Ok(()) => ok += 1,
                            Err(e) => {
                                eprintln!("recorderd hw-test: video {l:?}: {e}");
                                if failed.len() < 10 {
                                    failed.push(format!("{l:?} #{done}: {e}"));
                                }
                            }
                        }
                        std::thread::sleep(period);
                    }
                    done += 1;
                }
                let h = d.lock().expect("display").health();
                json!({
                    "toggles": done,
                    "calls_ok": ok,
                    "failed": failed,
                    "slowest_call_ms": slowest_ms as u64,
                    "period_ms": period.as_millis() as u64,
                    "health": serde_json::to_value(&h).unwrap_or(Value::Null),
                })
            })
        });
    if rear_toggles > 0 && toggler.is_none() {
        eprintln!("recorderd hw-test: --rear-display: the display did not start");
    }
    let (t0, i0) = cpu_jiffies();
    let u0 = crate::sys::usage();
    let mut temps = Vec::new();
    let begin = Instant::now();
    let bench = rgn_bench.then(|| match backend.osd.as_ref() {
        Some(o) => o.bench(),
        None => json!({"error": "MI_RGN did not start"}),
    });
    let osd = osd_load.map(|load| measure_osd(&backend, load, seconds));
    stop_perfd.store(true, Ordering::Relaxed);
    while osd.is_none() && begin.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_secs(5));
        temps.push(json!({
            "t_s": begin.elapsed().as_secs(),
            "soc_c": read_u64(SOC_TEMP),
            "ntc_c": read_u64(NTC),
        }));
        if read_u64(NTC).is_some_and(|t| t > 80) {
            eprintln!("recorderd hw-test: board above 80 °C, stopping early");
            break;
        }
    }
    let wall = begin.elapsed().as_secs_f64();
    let (t1, i1) = cpu_jiffies();
    let u1 = crate::sys::usage();
    let mono_now = clock.mono_us();
    // One still per size and camera, as the engine would ask (`<out>/still-*.jpg`).
    let mut stills = Vec::new();
    if backend.config().front.stills {
        use crate::hal::{JpegEncoder as _, JpegSize};
        use dtt_core::media::Camera;
        let mut j = backend.jpeg();
        for (cam, size) in [
            (Camera::Front, JpegSize::Thumb),
            (Camera::Front, JpegSize::Large),
            (Camera::Front, JpegSize::Photo),
            (Camera::Rear, JpegSize::Small),
        ] {
            let t = Instant::now();
            let name = format!("still-{cam:?}-{size:?}.jpg").to_lowercase();
            let r = j.encode(cam, size);
            stills.push(match r {
                Ok(b) => {
                    std::fs::write(out.join(&name), &b)?;
                    json!({"file": name, "bytes": b.len(), "ms": t.elapsed().as_millis() as u64})
                }
                Err(e) => json!({"file": name, "error": e.to_string()}),
            });
        }
    }
    super::pipeline::trace("hw-test: stopping readers");
    stop.store(true, Ordering::Relaxed);
    let rear_display = match toggler.map(|t| t.join()) {
        None if rear_toggles > 0 => json!({"error": "display not started"}),
        None => Value::Null,
        Some(Ok(v)) => v,
        Some(Err(_)) => json!({"error": "toggle thread panicked"}),
    };
    let mut errors = Vec::new();
    for t in threads {
        match t.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e.to_string()),
            Err(_) => errors.push("reader thread panicked".into()),
        }
    }
    mic_stop.store(true, Ordering::Relaxed);
    let mic_error = match mic.map(|t| t.join()) {
        None => Some("not started".to_owned()),
        Some(Ok(Ok(()))) => None,
        Some(Ok(Err(e))) => Some(e.to_string()),
        Some(Err(_)) => Some("microphone thread panicked".to_owned()),
    };
    super::pipeline::trace("hw-test: mic stop");
    super::audio::stop(backend.api());
    let m = mic_stats.lock().expect("stats").clone();
    let mic = json!({
        "frames": m.frames,
        "bytes": m.bytes,
        "first_frame_ms": m.first_at_ms,
        "pts_span_s": m.last_pts.saturating_sub(m.first_pts.unwrap_or(0)) as f64 / 1e6,
        "error": mic_error,
    });
    super::pipeline::trace("hw-test: readers joined");
    let rear_error = backend.rear_error.lock().expect("rear").clone();
    let iq = backend.iq.lock().expect("iq").clone();
    backend.stop();
    let streams: Vec<Value> = all
        .iter()
        .map(|(name, info, s)| {
            let s = s.lock().expect("stats").clone();
            let span = s.last_pts.saturating_sub(s.first_pts.unwrap_or(0)) as f64 / 1e6;
            json!({
                "stream": name,
                "size": [info.width, info.height],
                "frames": s.frames,
                "keys": s.keys,
                "bytes": s.bytes,
                "first_frame_ms": s.first_at_ms,
                "fps_by_pts": if span > 0.0 { ((s.frames.saturating_sub(1)) as f64 / span * 100.0).round() / 100.0 } else { 0.0 },
                "mbit_s": (s.bytes as f64 * 8.0 / wall / 1e4).round() / 100.0,
                "max_pts_gap_ms": s.max_gap_us / 1000,
                "last_pts_vs_clock_ms": (mono_now as i64 - s.last_pts as i64) / 1000,
                "layout": s.layout.json(),
            })
        })
        .collect();
    super::pipeline::trace("hw-test: report");
    let busy = (t1 - t0).saturating_sub(i1 - i0) as f64 / (t1 - t0).max(1) as f64;
    let proc_cpu = (u1.user_s - u0.user_s) + (u1.sys_s - u0.sys_s);
    Ok(json!({
        "seconds": (wall * 10.0).round() / 10.0,
        "bringup_ms": bringup_ms,
        "rear_error": rear_error,
        "iq_load": iq.map(|r| match r { Ok(n) => json!({"ok": true, "attempts": n}), Err(e) => json!({"ok": false, "error": e}) }),
        "errors": errors,
        "streams": streams,
        "mic": mic,
        "stills": stills,
        "system_cpu_pct": (busy * 1000.0).round() / 10.0,
        "process_cpu_pct_of_one_core": (proc_cpu / wall * 1000.0).round() / 10.0,
        "max_rss_mib": (u1.max_rss_bytes as f64 / 1048576.0 * 10.0).round() / 10.0,
        "temps": temps,
        "rear_display": rear_display,
        "osd_load": osd,
        "rgn_bench": bench,
    }))
}

/// Sleeps `d` in short steps (a stop signal ends it early).
fn nap(d: Duration) {
    let end = Instant::now() + d;
    while !crate::sys::STOP.load(Ordering::Relaxed) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(500)));
    }
}

/// CPU milliseconds a second of each named thread over a window.
fn per_s(then: &[TaskCpu], now: &[TaskCpu], secs: f64) -> Vec<(String, f64)> {
    cpu_since(then, now)
        .into_iter()
        .map(|(n, _, ms)| (n, ms / secs))
        .collect()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The `--osd-load` measurement: a quiet baseline, then the load (module docs).
fn measure_osd(backend: &Backend, load: Load, seconds: u64) -> Value {
    let Some(osd) = backend.osd.as_ref() else {
        return json!({"error": "MI_RGN did not start: no burn-in"});
    };
    // Quiet: no frame posted, so no region exists.
    let (k0, q0) = (kernel_threads(), Instant::now());
    nap(Duration::from_secs(seconds));
    let quiet = per_s(&k0, &kernel_threads(), q0.elapsed().as_secs_f64());
    // The load: frames and speeds as the engine posts them, on a thread of its own.
    let script = Script { load };
    let stop = AtomicBool::new(false);
    let (busy, kernel, window, error) = std::thread::scope(|sc| {
        std::thread::Builder::new()
            .name("osd-load".into())
            .spawn_scoped(sc, || {
                let mut base = script.frame(0);
                let mut said = String::new();
                let start = Instant::now();
                let mut k = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    // As the engine: a whole frame once a second, else a speed that reads anew.
                    if Script::whole(k) {
                        base = script.frame(k);
                        osd.post(&base);
                        said = base.burnin.speed_text(base.speed_mps);
                    } else {
                        let v = script.frame(k).speed_mps;
                        let text = base.burnin.speed_text(v);
                        if text != said {
                            osd.post_speed(v);
                            said = text;
                        }
                    }
                    k += 1;
                    let next = start + osdload::STEP * k as u32;
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
            })
            .expect("osd-load thread");
        nap(WARM_UP);
        let (t0, k0, w0) = (threads(), kernel_threads(), Instant::now());
        nap(Duration::from_secs(seconds));
        let window = w0.elapsed().as_secs_f64();
        let (t1, k1) = (threads(), kernel_threads());
        stop.store(true, Ordering::Relaxed);
        let error = osd.error.lock().expect("osd error").clone();
        (
            per_s(&t0, &t1, window),
            per_s(&k0, &k1, window),
            window,
            error,
        )
    });
    let mine: Vec<(String, f64)> = busy
        .iter()
        .filter(|(n, _)| OSD_THREADS.contains(&n.as_str()))
        .cloned()
        .collect();
    let threads_ms: f64 = mine.iter().map(|(_, v)| v).sum();
    // Kernel threads busier than in the quiet: work the burn-in may have handed on.
    let mut extra: Vec<(String, f64)> = kernel
        .iter()
        .map(|(n, v)| {
            let q = quiet.iter().find(|(m, _)| m == n).map_or(0.0, |(_, q)| *q);
            (n.clone(), v - q)
        })
        .filter(|(_, d)| *d > 0.05)
        .collect();
    extra.sort_by(|a, b| b.1.total_cmp(&a.1));
    let kernel_ms: f64 = extra.iter().map(|(_, v)| v).sum();
    let total = threads_ms + kernel_ms;
    json!({
        "load": format!("{load:?}").to_lowercase(),
        "window_s": round2(window),
        "osd_threads_ms_per_s": mine.iter().map(|(n, v)| json!({"thread": n, "ms_per_s": round2(*v)})).collect::<Vec<_>>(),
        "kernel_threads_extra_ms_per_s": round2(kernel_ms),
        "kernel_threads_extra": extra.iter().take(6).map(|(n, v)| json!({"thread": n, "ms_per_s": round2(*v)})).collect::<Vec<_>>(),
        "busiest_threads_ms_per_s": busy.iter().take(8).map(|(n, v)| json!({"thread": n, "ms_per_s": round2(*v)})).collect::<Vec<_>>(),
        "total_ms_per_s": round2(total),
        "pct_of_one_core": round2(total / 10.0),
        "pct_of_one_core_osd_threads_only": round2(threads_ms / 10.0),
        "budget_pct": OSD_BUDGET_MS_PER_S / 10.0,
        "under_budget": total <= OSD_BUDGET_MS_PER_S,
        "burn_in_error": error,
    })
}

/// A stand-in for perfd: every connection gets the script's feed lines, one a step, as
/// `subscribe live` would.
fn fake_perfd(script: Script, stop: Arc<AtomicBool>) -> io::Result<()> {
    use std::io::BufRead as _;
    use std::os::unix::net::UnixListener;
    let _ = std::fs::remove_file(FAKE_PERFD);
    let l = UnixListener::bind(FAKE_PERFD)?;
    l.set_nonblocking(true)?;
    std::thread::Builder::new()
        .name("fake-perfd".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok((s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                let _ = s.set_nonblocking(false);
                let mut line = String::new();
                let Ok(mut w) = s.try_clone() else { continue };
                if io::BufReader::new(s).read_line(&mut line).is_err() {
                    continue;
                }
                let start = Instant::now();
                let mut k = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let Some(v) = script.feed_line(k) else { break };
                    if writeln!(w, "{v}").is_err() {
                        break;
                    }
                    k += 1;
                    let next = start + osdload::STEP * k as u32;
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
            }
            let _ = std::fs::remove_file(FAKE_PERFD);
        })?;
    Ok(())
}
