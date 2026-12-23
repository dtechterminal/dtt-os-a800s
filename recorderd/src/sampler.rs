//! Per-thread CPU and page faults of recorderd, sampled every [`WINDOW_S`] seconds on the
//! `tick` thread (status with `detail`: `pipeline.threads`).
//!
//! One sample reads the CPU clock and `stat` of every thread of the process
//! ([`crate::sys::threads`]): a `clock_gettime` and a small `/proc` read each, about 30 threads
//! on the camera, estimated at 2 ms of CPU per sample (0.2 ms/s; not measured on the camera
//! yet). The table holds the sampler's own cost: it is the `tick` thread's row, and `sample_ms`
//! is the wall time of the last sample.
//!
//! The CPU clock is the scheduler's own count of a thread's time, in nanoseconds
//! ([`crate::sys::thread_run_ns`]). The camera's kernel has it without `schedstat`, which is
//! compiled out there. A kernel that refuses it leaves the reading of before: `schedstat`, else
//! the 10 ms ticks. The table's `source` says which it was, and the first table that is not
//! from the CPU clocks says so in the log.
//!
//! The camera's CPU clock is not fixed, so each figure is also given at 1.0 GHz: multiplied
//! by the window's mean clock over 1 GHz. The mean comes from cpufreq's `time_in_state`
//! where the kernel keeps it (exact), else from `scaling_cur_freq` read once a second.

use std::time::Instant;

use serde_json::{Value, json};

use crate::sys::{CpuSource, TaskCpu, TaskDelta, read_small, since, threads};

/// Seconds between two samples.
pub const WINDOW_S: u32 = 10;

/// cpufreq of the first core (the A800S's two cores share one clock).
pub const CPUFREQ: &str = "/sys/devices/system/cpu/cpu0/cpufreq";

/// `stats/time_in_state`: one `<kHz> <time in 10 ms>` line per frequency.
pub fn parse_time_in_state(text: &str) -> Vec<(u64, u64)> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
        })
        .collect()
}

/// The mean clock (kHz) between two `time_in_state` readings, weighted by the time spent at
/// each frequency; `None` if no time passed in any state.
pub fn mean_khz(then: &[(u64, u64)], now: &[(u64, u64)]) -> Option<u64> {
    let (mut sum, mut time) = (0u128, 0u128);
    for &(khz, t) in now {
        let before = then.iter().find(|x| x.0 == khz).map_or(0, |x| x.1);
        let dt = u128::from(t.saturating_sub(before));
        sum += u128::from(khz) * dt;
        time += dt;
    }
    (time > 0).then(|| (sum / time) as u64)
}

/// Where the window's mean clock comes from.
enum Freq {
    /// `time_in_state` at the window's start.
    States(Vec<(u64, u64)>),
    /// Sum and count of `scaling_cur_freq` readings in the window.
    Samples(u64, u32),
    /// No cpufreq (the host).
    None,
}

/// The sampler's state between two calls.
pub struct Sampler {
    dir: String,
    then: Vec<TaskCpu>,
    since: Instant,
    seconds: u32,
    freq: Freq,
    /// Whether the log has it that the threads' CPU clocks cannot be read.
    said: bool,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new(CPUFREQ)
    }
}

impl Sampler {
    /// A sampler reading cpufreq from `dir` ([`CPUFREQ`] on the camera). Takes the first
    /// sample.
    pub fn new(dir: &str) -> Self {
        let mut s = Self {
            dir: dir.to_owned(),
            then: threads(),
            since: Instant::now(),
            seconds: 0,
            freq: Freq::None,
            said: false,
        };
        s.freq = match s.states() {
            Some(v) => Freq::States(v),
            None if s.cur_khz().is_some() => Freq::Samples(0, 0),
            None => Freq::None,
        };
        s
    }

    fn states(&self) -> Option<Vec<(u64, u64)>> {
        let mut buf = [0u8; 1024];
        let path = format!("{}/stats/time_in_state", self.dir);
        let v = parse_time_in_state(read_small(&path, &mut buf)?);
        (!v.is_empty()).then_some(v)
    }

    fn cur_khz(&self) -> Option<u64> {
        let mut buf = [0u8; 32];
        let path = format!("{}/scaling_cur_freq", self.dir);
        read_small(&path, &mut buf)?.trim().parse().ok()
    }

    /// Called once a second. Every [`WINDOW_S`]th call samples the threads and returns the
    /// table for status; the others at most read the current clock.
    pub fn second(&mut self) -> Option<Value> {
        self.seconds += 1;
        if matches!(self.freq, Freq::Samples(..))
            && let Some(khz) = self.cur_khz()
            && let Freq::Samples(sum, n) = &mut self.freq
        {
            *sum += khz;
            *n += 1;
        }
        if self.seconds < WINDOW_S {
            return None;
        }
        self.seconds = 0;
        Some(self.sample())
    }

    /// Samples now and returns the table of the window that ends here.
    pub fn sample(&mut self) -> Value {
        let t0 = Instant::now();
        let now = threads();
        let secs = self.since.elapsed().as_secs_f64();
        let (khz, source) = match std::mem::replace(&mut self.freq, Freq::None) {
            Freq::States(then) => {
                let states = self.states().unwrap_or_default();
                let mean = mean_khz(&then, &states).or_else(|| self.cur_khz());
                self.freq = Freq::States(states);
                (mean, "time_in_state")
            }
            Freq::Samples(sum, n) => {
                self.freq = Freq::Samples(0, 0);
                ((n > 0).then(|| sum / u64::from(n)), "scaling_cur_freq")
            }
            Freq::None => (None, "none"),
        };
        let mut v = table(&since(&self.then, &now), &now, secs, khz);
        v["freq_source"] = json!(source);
        v["uptime_s"] = json!(crate::sys::uptime());
        if let Some(line) = self.fallback(&now) {
            eprintln!("{line}");
        }
        self.then = now;
        self.since = Instant::now();
        v["sample_ms"] = json!(round2(t0.elapsed().as_secs_f64() * 1000.0));
        v
    }

    /// The log line of the first sample without a single CPU clock; `None` after it.
    fn fallback(&mut self, now: &[TaskCpu]) -> Option<String> {
        let source = source(now);
        if self.said || now.iter().any(|t| t.source == CpuSource::CpuClock) || now.is_empty() {
            return None;
        }
        self.said = true;
        Some(format!(
            "recorderd: the threads' CPU clocks cannot be read; pipeline.threads is from {source}"
        ))
    }
}

/// Where the figures of `now` come from: `cpuclock`, `schedstat` or `ticks`; `mixed` when not
/// all threads were read the same way (one that ended during the sample), `none` without any.
fn source(now: &[TaskCpu]) -> &'static str {
    let Some(first) = now.first() else {
        return "none";
    };
    if now.iter().all(|t| t.source == first.source) {
        first.source.name()
    } else {
        "mixed"
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The table of one window: per thread name (threads of one name are added up, `n` says how
/// many) the CPU in ms per second, the same at 1.0 GHz, the faults of the window, and the
/// totals since the threads started, for a check against `/proc` over any span: `total_ms`
/// from the source the window figures use ([`source`]), and `total_stat_ms` always from the ticks (`stat` fields 14 and 15), which is what
/// a shell reads. The two differ for a thread that runs in short bursts: the ticks only
/// sample who is running 100 times a second.
/// `used`: what each thread used in the window; `now`: the sample that ended it.
pub fn table(used: &[TaskDelta], now: &[TaskCpu], secs: f64, mean_khz: Option<u64>) -> Value {
    struct Row {
        name: String,
        n: u32,
        ms: f64,
        minflt: u64,
        majflt: u64,
        total_ms: f64,
        total_stat_ms: u64,
        total_minflt: u64,
        total_majflt: u64,
    }
    let secs = secs.max(0.001);
    let scale = mean_khz.map(|k| k as f64 / 1e6);
    let mut rows: Vec<Row> = Vec::new();
    for d in used {
        let t = now.iter().find(|t| t.tid == d.tid);
        let total_ms = t.map_or(0.0, |t| match t.run_ns {
            Some(ns) => ns as f64 / 1e6,
            None => t.cpu_ms as f64,
        });
        let (tmin, tmaj) = t.map_or((0, 0), |t| (t.minflt, t.majflt));
        let stat_ms = t.map_or(0, |t| t.cpu_ms);
        match rows.iter_mut().find(|r| r.name == d.name) {
            Some(r) => {
                r.n += 1;
                r.ms += d.cpu_ms;
                r.minflt += d.minflt;
                r.majflt += d.majflt;
                r.total_ms += total_ms;
                r.total_stat_ms += stat_ms;
                r.total_minflt += tmin;
                r.total_majflt += tmaj;
            }
            None => rows.push(Row {
                name: d.name.clone(),
                n: 1,
                ms: d.cpu_ms,
                minflt: d.minflt,
                majflt: d.majflt,
                total_ms,
                total_stat_ms: stat_ms,
                total_minflt: tmin,
                total_majflt: tmaj,
            }),
        }
    }
    rows.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    let total: f64 = rows.iter().map(|r| r.ms).sum::<f64>() / secs;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            let per_s = r.ms / secs;
            json!({
                "name": r.name,
                "n": r.n,
                "ms_per_s": round2(per_s),
                "at_1ghz": scale.map(|s| round2(per_s * s)),
                "minflt": r.minflt,
                "majflt": r.majflt,
                "total_ms": round2(r.total_ms),
                "total_stat_ms": r.total_stat_ms,
                "total_minflt": r.total_minflt,
                "total_majflt": r.total_majflt,
            })
        })
        .collect();
    json!({
        "window_s": round2(secs),
        "mean_khz": mean_khz,
        "source": source(now),
        "total_ms_per_s": round2(total),
        "total_at_1ghz": scale.map(|s| round2(total * s)),
        "threads": list,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(tid: u32, name: &str, run_ms: u64, minflt: u64, majflt: u64) -> TaskCpu {
        TaskCpu {
            tid,
            name: name.into(),
            cpu_ms: run_ms,
            run_ns: Some(run_ms * 1_000_000),
            source: CpuSource::CpuClock,
            minflt,
            majflt,
        }
    }

    #[test]
    fn the_table_adds_up_threads_of_one_name_and_normalises_to_1_ghz() {
        let then = [
            task(10, "venc-front-main", 1000, 40, 0),
            task(11, "ipc-conn", 50, 5, 0),
            task(12, "ipc-conn", 70, 5, 1),
            task(13, "tick", 8, 2, 0),
        ];
        let now = [
            task(10, "venc-front-main", 1125, 40, 0),
            task(11, "ipc-conn", 60, 9, 0),
            task(12, "ipc-conn", 90, 5, 3),
            task(13, "tick", 11, 2, 0),
            // Started in the window: counted from zero.
            task(14, "card-format", 5, 12, 0),
        ];
        let v = table(&since(&then, &now), &now, 10.0, Some(1_200_000));
        assert_eq!(v["window_s"], 10.0);
        assert_eq!(v["mean_khz"], 1_200_000);
        assert_eq!(v["source"], "cpuclock");
        let t = v["threads"].as_array().unwrap();
        let names: Vec<&str> = t.iter().map(|r| r["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            ["venc-front-main", "ipc-conn", "card-format", "tick"]
        );
        assert_eq!(t[0]["ms_per_s"], 12.5);
        assert_eq!(t[0]["at_1ghz"], 15.0);
        assert_eq!(t[0]["total_ms"], 1125.0);
        assert_eq!(t[0]["total_stat_ms"], 1125);
        assert_eq!(t[1]["total_stat_ms"], 150);
        assert_eq!((&t[1]["n"], &t[1]["ms_per_s"]), (&json!(2), &json!(3.0)));
        assert_eq!((&t[1]["minflt"], &t[1]["majflt"]), (&json!(4), &json!(2)));
        assert_eq!(t[1]["total_majflt"], 3);
        assert_eq!(t[3]["ms_per_s"], 0.3);
        assert_eq!(v["total_ms_per_s"], 16.3);
        assert_eq!(v["total_at_1ghz"], 19.56);
        // No cpufreq: the plain figures only.
        let v = table(&since(&then, &now), &now, 10.0, None);
        assert_eq!(v["mean_khz"], Value::Null);
        assert_eq!(v["threads"][0]["at_1ghz"], Value::Null);
    }

    /// The table names the ruler it was read with, and a kernel without the threads' CPU
    /// clocks is said once.
    #[test]
    fn the_table_names_its_source_and_a_fallback_is_said_once() {
        let from = |source| {
            let mut t = task(10, "tick", 100, 0, 0);
            t.source = source;
            t
        };
        let (clock, sched, ticks) = (
            from(CpuSource::CpuClock),
            from(CpuSource::Schedstat),
            from(CpuSource::Ticks),
        );
        assert_eq!(source(&[]), "none");
        assert_eq!(source(&[clock.clone(), clock.clone()]), "cpuclock");
        assert_eq!(source(std::slice::from_ref(&sched)), "schedstat");
        assert_eq!(source(std::slice::from_ref(&ticks)), "ticks");
        assert_eq!(source(&[clock.clone(), ticks.clone()]), "mixed");
        let mut s = Sampler::new("/no/such/cpufreq");
        assert_eq!(s.fallback(&[]), None);
        assert_eq!(s.fallback(std::slice::from_ref(&clock)), None);
        // One thread that ended during the sample is no refusal.
        assert_eq!(s.fallback(&[clock, ticks.clone()]), None);
        assert_eq!(
            s.fallback(std::slice::from_ref(&ticks)).as_deref(),
            Some(
                "recorderd: the threads' CPU clocks cannot be read; pipeline.threads is from ticks"
            )
        );
        assert_eq!(s.fallback(&[ticks]), None);
        assert_eq!(s.fallback(&[sched]), None);
    }

    #[test]
    fn the_mean_clock_is_weighted_by_time_in_state() {
        let then = parse_time_in_state("400000 1000\n800000 500\n1008000 200\n1200000 0\n");
        assert_eq!(then.len(), 4);
        // 250 ticks at 400 MHz, 750 at 1008 MHz.
        let now = parse_time_in_state("400000 1250\n800000 500\n1008000 950\n1200000 0\n");
        assert_eq!(mean_khz(&then, &now), Some(856_000));
        assert_eq!(mean_khz(&now, &now), None);
        assert!(parse_time_in_state("not a table\n").is_empty());
    }

    #[test]
    fn a_sampler_reads_cpufreq_from_its_directory() {
        let dir = std::env::temp_dir().join(format!("recorderd-cpufreq-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("stats")).unwrap();
        // Only scaling_cur_freq: sampled once a second, the mean of the readings.
        std::fs::write(dir.join("scaling_cur_freq"), "800000\n").unwrap();
        let mut s = Sampler::new(dir.to_str().unwrap());
        for _ in 0..WINDOW_S - 1 {
            assert!(s.second().is_none());
        }
        std::fs::write(dir.join("scaling_cur_freq"), "1200000\n").unwrap();
        let v = s.second().expect("the tenth second samples");
        assert_eq!(v["freq_source"], "scaling_cur_freq");
        assert_eq!(v["mean_khz"], 840_000);
        assert!(v["sample_ms"].as_f64().unwrap() >= 0.0);
        // With time_in_state the mean is the weighted one.
        std::fs::write(dir.join("stats/time_in_state"), "400000 10\n1200000 10\n").unwrap();
        let mut s = Sampler::new(dir.to_str().unwrap());
        std::fs::write(dir.join("stats/time_in_state"), "400000 20\n1200000 40\n").unwrap();
        let v = s.sample();
        assert_eq!(v["freq_source"], "time_in_state");
        assert_eq!(v["mean_khz"], 1_000_000);
        // No cpufreq at all (the host): no clock, the table still comes.
        let mut s = Sampler::new("/no/such/cpufreq");
        let v = s.sample();
        assert_eq!(
            (&v["freq_source"], &v["mean_khz"]),
            (&json!("none"), &Value::Null)
        );
        assert!(v["threads"].is_array());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
