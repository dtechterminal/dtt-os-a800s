//! `recorderd ab-test`: the picture A/B harness, camera side.
//!
//! Brings the cameras up once, waits for the IQ load, then for each variant applies its
//! settings live (the same path the phone app uses: [`Settings::patch`] then
//! [`EncoderControl::tune`]; a variant with another `denoise_temporal` level restarts the front
//! pipeline, the only way that level changes), lets the ISP and rate control settle, and records the front main
//! stream to `<out>/<n>-<variant>.h265`. The bench scene must not change during a run.
//! `recorderd ab-crops` (on the Mac) turns the clips into side-by-side 100 % crops.
//!
//! A variant is a preset name (`stock`, `sharper`, `night`) or `name:id=value,id=value`
//! with any settings ids, e.g. `sharp80:sharpness=80,front_bitrate_mbps=60`.

use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Backend, BackendConfig, pipeline};
use crate::hal::EncoderControl as _;
use crate::hal::sim::SystemClock;
use crate::settings::Settings;

/// One variant: a name and a settings patch.
#[derive(Debug, Clone)]
pub struct Variant {
    /// File-name safe label.
    pub name: String,
    /// Settings patch (on top of the defaults).
    pub patch: serde_json::Map<String, Value>,
}

/// Parses `stock`, `night` or `label:id=value,id=value`.
pub fn parse_variant(s: &str) -> Result<Variant, String> {
    let (name, rest) = match s.split_once(':') {
        Some((n, r)) => (n, Some(r)),
        None => (s, None),
    };
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("bad variant name {name:?}"));
    }
    let mut patch = serde_json::Map::new();
    match rest {
        None => {
            patch.insert("picture_preset".into(), json!(name));
        }
        Some(r) => {
            for kv in r.split(',').filter(|x| !x.is_empty()) {
                let (k, v) = kv
                    .split_once('=')
                    .ok_or_else(|| format!("{kv:?} is not id=value"))?;
                let v = v
                    .parse::<i64>()
                    .map(Value::from)
                    .or_else(|_| v.parse::<bool>().map(Value::from))
                    .unwrap_or_else(|_| Value::from(v));
                patch.insert(k.into(), v);
            }
        }
    }
    // Check it now, not after a minute of recording.
    Settings::default()
        .patch(&patch)
        .map_err(|e| format!("{name}: {e:?}"))?;
    Ok(Variant {
        name: name.into(),
        patch,
    })
}

/// Runs the variants; returns a report. `settle_s` of each variant is not recorded.
pub fn run(
    cfg: BackendConfig,
    variants: &[Variant],
    settle_s: u64,
    record_s: u64,
    out: &Path,
) -> io::Result<Value> {
    std::fs::create_dir_all(out)?;
    let clock = SystemClock::default();
    let backend = Backend::start(cfg, &clock)?;
    let mut control = backend.control();
    // The front main stream goes to whichever file is current (none while settling).
    let sink: Arc<Mutex<Option<BufWriter<File>>>> = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let sink = sink.clone();
        let stop = stop.clone();
        let mut src = backend
            .venc_sources()
            .into_iter()
            .next()
            .expect("front main source");
        std::thread::spawn(move || -> io::Result<()> {
            while !stop.load(Ordering::Relaxed) {
                let Some(au) = src.read(200)? else { continue };
                if let Some(f) = sink.lock().expect("sink").as_mut() {
                    f.write_all(&au.data)?;
                }
            }
            Ok(())
        })
    };
    // Wait for the IQ load (the stock tables are what the picture settings scale).
    let t0 = Instant::now();
    while backend.pristine_dump().is_none() && t0.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(250));
    }
    let tables = backend.pristine_dump();
    if let Some(t) = &tables {
        std::fs::write(
            out.join("isp-tables.json"),
            serde_json::to_vec_pretty(t).unwrap_or_default(),
        )?;
    }
    let mut report = Vec::new();
    // The 3DNR level only changes with a restart of the front pipeline (it is never set live,
    // `plan_tune`): a variant with another level restarts it, as a fault restart would.
    let mut nr3d = backend.config().front.nr3d;
    for (i, v) in variants.iter().enumerate() {
        let mut s = Settings::default();
        let _ = s.patch(&v.patch);
        let failed = control.tune(&s.tuning());
        let want = backend.config().front.nr3d;
        if want != nr3d {
            control.restart(crate::hal::StreamId::FRONT_MAIN)?;
            nr3d = want;
            // The IQ load after a restart takes about a second (`load_iq_when_ready`).
            std::thread::sleep(Duration::from_secs(2));
        }
        std::thread::sleep(Duration::from_secs(settle_s));
        let file = out.join(format!("{i}-{}.h265", v.name));
        // A key frame starts each file, so every clip decodes on its own.
        *sink.lock().expect("sink") = Some(BufWriter::with_capacity(1 << 20, File::create(&file)?));
        let _ = pipeline::request_idr(backend.api(), pipeline::chn::FRONT_MAIN);
        std::thread::sleep(Duration::from_secs(record_s));
        if let Some(mut f) = sink.lock().expect("sink").take() {
            f.flush()?;
        }
        let bytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        report.push(json!({
            "variant": v.name,
            "patch": v.patch,
            "file": file.file_name().map(|n| n.to_string_lossy().into_owned()),
            "mbit_s": (bytes as f64 * 8.0 / record_s.max(1) as f64 / 1e4).round() / 100.0,
            "failed": failed,
        }));
    }
    stop.store(true, Ordering::Relaxed);
    let read = reader.join();
    let iq = backend.iq.lock().expect("iq").clone();
    backend.stop();
    Ok(json!({
        "iq_load": format!("{iq:?}"),
        "isp_tables": tables.is_some(),
        "reader": match read { Ok(Ok(())) => "ok".to_owned(), Ok(Err(e)) => e.to_string(), Err(_) => "panicked".into() },
        "variants": report,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_parse_and_check() {
        let v = parse_variant("night").unwrap();
        assert_eq!(v.patch["picture_preset"], json!("night"));
        let v = parse_variant("s80:sharpness=80,front_bitrate_mbps=60").unwrap();
        assert_eq!(v.patch["sharpness"], json!(80));
        assert!(parse_variant("bad:sharpness=200").is_err());
        assert!(parse_variant("x:nonsense=1").is_err());
        assert!(parse_variant("a b").is_err());
    }
}
