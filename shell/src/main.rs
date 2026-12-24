//! `shell` on the camera.
//!
//! ```text
//! shell [run] [--fb PATH] [--format argb4444|argb8888|argb1555] [--settings PATH]
//!       [--display-file PATH] [--camweb-ctl PATH] [--powerd PATH] [--recorderd PATH] [--netd PATH] [--perfd PATH]
//!       [--supervisor PATH] [--speedcam PATH] [--socket PATH]
//!       [--start-picture PATH] [--navd-file PATH] [--language-pack PATH]
//! shell probe-keys [--keys-device NAME]   print evdev key codes (Phase 0)
//! shell stockbridge [OPTIONS]             Phase 1 feed adapter (feature `stockbridge`)
//! shell powerd [OPTIONS]                  power and heat service (feature `powerd`, powerd/)
//! shell bench [SECONDS]                   simulated drive: redraws and peak RSS
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};

use shell::device::{self, Config};
use shell::gfx::PixelFormat;

/// Counts heap bytes so `bench` can report the peak (the frame buffer itself is device memory).
struct Counting;
static HEAP: AtomicUsize = AtomicUsize::new(0);
static HEAP_PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator; only adds counters.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: same contract as System.alloc.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = HEAP.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            HEAP_PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: same contract as System.dealloc.
        unsafe { System.dealloc(p, l) };
        HEAP.fetch_sub(l.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn usage() -> ExitCode {
    eprintln!(
        "usage: shell [run|probe-keys|bench [SECONDS]] [--fb PATH] [--format F] [--settings PATH] ..."
    );
    ExitCode::from(2)
}

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // powerd runs from this binary on the camera: it shares std and serde_json with shell,
    // where its own binary would not fit the slot (powerd/README.md).
    #[cfg(feature = "powerd")]
    if args.first().map(String::as_str) == Some("powerd") {
        return powerd::cli::main(&args[1..]);
    }
    #[cfg(feature = "stockbridge")]
    if args.first().map(String::as_str) == Some("stockbridge") {
        if args.get(1).map(String::as_str) == Some("query") {
            return match stockbridge::query(&args[2..]) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("stockbridge: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        return match stockbridge::parse_args(&args[1..]).map(stockbridge::run) {
            Ok(Ok(())) => ExitCode::SUCCESS,
            Ok(Err(e)) => {
                eprintln!("stockbridge: {e}");
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("stockbridge: {e}\nusage: shell {}", stockbridge::USAGE);
                ExitCode::from(2)
            }
        };
    }
    let mut cfg = Config::default();
    let mut cmd = "run".to_string();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(flag) = a.strip_prefix("--") {
            let Some(v) = args.get(i + 1) else {
                return usage();
            };
            match flag {
                "fb" => cfg.fb = v.into(),
                "format" => match serde_json::from_value::<PixelFormat>(serde_json::json!(v)) {
                    Ok(f) => cfg.format = f,
                    Err(_) => return usage(),
                },
                "settings" => cfg.settings = v.into(),
                "display-file" => cfg.display_file = v.into(),
                "camweb-ctl" => cfg.camweb_ctl = v.into(),
                "powerd" => cfg.powerd = v.into(),
                "recorderd" => cfg.recorderd = v.into(),
                "netd" => cfg.netd = v.into(),
                "perfd" => cfg.perfd = v.into(),
                "supervisor" => cfg.supervisor = v.into(),
                "speedcam" => cfg.speedcam = v.into(),
                "navd-file" => cfg.navd_file = v.into(),
                "socket" => cfg.socket = v.into(),
                "start-picture" => cfg.start_picture = v.into(),
                "language-pack" => cfg.language_pack = v.into(),
                "keys-device" => cfg.keys_device = v.into(),
                _ => return usage(),
            }
            i += 2;
        } else {
            positional.push(a.clone());
            i += 1;
        }
    }
    if let Some(c) = positional.first() {
        cmd = c.clone();
    }
    let result = match cmd.as_str() {
        "run" => {
            // The overlay is cleared on every way out (device::guard_overlay), so dtt-ui
            // `exec`s the shell instead of staying resident to clear it.
            let fb = cfg.fb.clone();
            device::guard_overlay(&fb);
            let r = device::run(cfg);
            let why = match &r {
                Ok(()) => "stop signal".to_string(),
                Err(e) => format!("exited ({e})"),
            };
            device::clear_overlay(&fb, &why);
            device::end_by_stop_signal();
            r
        }
        "probe-keys" => device::probe_keys(&cfg.keys_device),
        "bench" => {
            let secs = positional
                .get(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(600);
            let settings = shell::model::Settings::load(&cfg.settings);
            let language = settings.language;
            // What the language in use keeps on the heap, without the rest of the shell.
            let before = HEAP.load(Ordering::Relaxed);
            shell::i18n::keep_in(&cfg.language_pack);
            shell::i18n::set(language);
            let kept = HEAP.load(Ordering::Relaxed).saturating_sub(before);
            let most = HEAP_PEAK.load(Ordering::Relaxed).saturating_sub(before);
            let r = shell::sim::bench(secs, cfg.format, settings);
            println!(
                "language {}: {} KiB of heap, {} KiB while it is inflated",
                language.code(),
                kept / 1024,
                most / 1024
            );
            println!(
                "simulated {} s, {} status updates: {} frames ({} full), {} skipped, {:.0} px/frame avg, {:.2} frames/s, host CPU {:.0} ms ({:.2} ms/frame)",
                r.seconds,
                r.updates,
                r.frames,
                r.full_frames,
                r.skipped,
                r.pixels as f64 / r.frames.max(1) as f64,
                r.frames as f64 / r.seconds.max(1) as f64,
                r.cpu_ms,
                r.cpu_ms / r.frames.max(1) as f64
            );
            println!(
                "peak heap {} KiB (of which scene buffer {} KiB and simulated frame buffer {} KiB), peak RSS {} KiB",
                HEAP_PEAK.load(Ordering::Relaxed) / 1024,
                896 * 512 * 4 / 1024,
                896 * 512 * cfg.format.bpp() / 1024,
                shell::sim::peak_rss() / 1024
            );
            Ok(())
        }
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("shell: {e}");
            ExitCode::FAILURE
        }
    }
}
