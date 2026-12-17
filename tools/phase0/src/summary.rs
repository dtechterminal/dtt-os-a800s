//! `summary`: numbers for docs/PHASE0.md from samples.txt.

use crate::die;
use crate::py::{
    self, MIB, Num, OMap, avg, f1, first_int, fmax, fmin, int10, pct, split_ws, strip,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

#[derive(Default)]
struct Sample {
    cpu: HashMap<String, Vec<i64>>,
    mem: HashMap<String, i64>,
    disk: OMap<String, Vec<i64>>,
    /// pid -> (comm, utime + stime, rss pages)
    procs: OMap<i64, (String, i64, i64)>,
    temp: HashMap<String, Option<Num>>,
    freq: Vec<i64>,
    rec: Option<String>,
    up: Option<f64>,
}

/// `re.match(r"(\w+):\s+(\d+)", val)`
fn meminfo(val: &str) -> Option<(String, i64)> {
    let n: usize = val
        .chars()
        .take_while(|&c| c.is_alphanumeric() || c == '_')
        .map(char::len_utf8)
        .sum();
    if n == 0 {
        return None;
    }
    let rest = val[n..].strip_prefix(':')?;
    let t = rest.trim_start_matches(py::is_space);
    if t.len() == rest.len() {
        return None;
    }
    let d = py::leading_digits(t);
    (!d.is_empty()).then(|| (val[..n].to_string(), int10(d)))
}

/// `re.search(r"/proc/\d+/stat$", path)`
fn is_proc_stat(path: &str) -> bool {
    let Some(rest) = path.strip_suffix("/stat") else {
        return false;
    };
    let n = rest.bytes().rev().take_while(u8::is_ascii_digit).count();
    n > 0 && rest[..rest.len() - n].ends_with("/proc/")
}

/// `re.search(r"thermal_zone\d+", path).group()`
fn thermal_zone(path: &str) -> String {
    for (i, m) in path.match_indices("thermal_zone") {
        let d = py::leading_digits(&path[i + m.len()..]);
        if !d.is_empty() {
            return format!("{m}{d}");
        }
    }
    panic!("'NoneType' object has no attribute 'group' (no thermal_zone<N> in {path:?})");
}

fn parse_samples(path: &Path) -> (HashMap<String, String>, Vec<Sample>) {
    let raw = std::fs::read(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let text = py::universal_newlines(&String::from_utf8_lossy(&raw));
    let mut header = HashMap::new();
    let mut samples: Vec<Sample> = Vec::new();
    for line in py::file_lines(&text) {
        if line.starts_with("# phase0 samples") {
            header = split_ws(line)
                .into_iter()
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            continue;
        }
        if line.starts_with("@@ ") {
            samples.push(Sample::default());
            continue;
        }
        let Some(cur) = samples.last_mut() else {
            continue;
        };
        let Some((p, val)) = line.split_once(':') else {
            continue;
        };
        if p.ends_with("/proc/uptime") {
            cur.up = Some(py::float(split_ws(val)[0]));
        } else if p.ends_with("/proc/stat") {
            if val.starts_with("cpu") {
                let f = split_ws(val);
                cur.cpu
                    .insert(f[0].to_string(), f[1..].iter().map(|x| int10(x)).collect());
            }
        } else if p.ends_with("/proc/meminfo") {
            if let Some((k, v)) = meminfo(val) {
                cur.mem.insert(k, v);
            }
        } else if p.ends_with("/proc/diskstats") {
            let f = split_ws(val);
            if f.len() >= 14 {
                cur.disk.insert(
                    f[2].to_string(),
                    f[3..14].iter().map(|x| int10(x)).collect(),
                );
            }
        } else if is_proc_stat(p) {
            let (Some(r), Some(l)) = (val.rfind(')'), val.find('(')) else {
                continue;
            };
            let pid = int10(strip(&val[..l]));
            let comm = if r > l { &val[l + 1..r] } else { "" };
            let mut after = val[r + 1..].chars();
            after.next();
            let rest = split_ws(after.as_str());
            if rest.len() > 21 {
                cur.procs.insert(
                    pid,
                    (
                        comm.to_string(),
                        int10(rest[11]) + int10(rest[12]),
                        int10(rest[21]),
                    ),
                );
            }
        } else if p.ends_with("/NTC") {
            cur.temp
                .insert("NTC".into(), first_int(Some(val)).map(Num::Int));
        } else if p.ends_with("/TEMP_R") {
            cur.temp
                .insert("TEMP_R".into(), first_int(Some(val)).map(Num::Int));
        } else if p.contains("thermal_zone") {
            let v = first_int(Some(val));
            let z = thermal_zone(p);
            let v = v.map(|v| {
                if v != 0 && v.abs() > 1000 {
                    Num::Float(v as f64 / 1000.0)
                } else {
                    Num::Int(v)
                }
            });
            cur.temp.insert(z, v);
        } else if p.ends_with("scaling_cur_freq") {
            let t = strip(val);
            cur.freq.push(if t.is_empty() { 0 } else { int10(t) });
        } else if p.ends_with("/rec_status") {
            cur.rec = Some(strip(val).to_string());
        }
    }
    samples.retain(|s| s.up.is_some());
    (header, samples)
}

struct Proc {
    comm: String,
    cpu: Vec<f64>,
    rss: Vec<i64>,
}

pub fn cmd_summary(outdir: &str, replaced: &BTreeSet<String>) -> i32 {
    let path = if Path::new(outdir).is_dir() {
        Path::new(outdir).join("samples.txt")
    } else {
        outdir.into()
    };
    let (header, s) = parse_samples(&path);
    if s.len() < 2 {
        println!("FAIL: fewer than two samples");
        return 1;
    }
    let hz = header.get("hz").map_or(100, |v| int10(v));
    let page = header.get("page").map_or(4096, |v| int10(v));
    let sampler = header.get("pid");
    let ncores = match s[0].cpu.keys().filter(|k| *k != "cpu").count() {
        0 => 1,
        n => n as i64,
    };
    let up = |x: &Sample| x.up.expect("filtered");
    let dur = up(&s[s.len() - 1]) - up(&s[0]);

    let (mut busy, mut iowait, mut idle) = (Vec::new(), Vec::new(), Vec::new());
    for w in s.windows(2) {
        let (Some(ca), Some(cb)) = (w[0].cpu.get("cpu"), w[1].cpu.get("cpu")) else {
            continue;
        };
        if ca.is_empty() || cb.is_empty() {
            continue;
        }
        let d: Vec<i64> = ca.iter().zip(cb).map(|(x, y)| y - x).collect();
        let tot: i64 = d.iter().take(8).sum();
        if tot <= 0 {
            continue;
        }
        idle.push((100 * d[3]) as f64 / tot as f64);
        iowait.push((100 * d[4]) as f64 / tot as f64);
        busy.push((100 * (tot - d[3] - d[4])) as f64 / tot as f64);
    }

    // per process: CPU % of the whole CPU (all cores) and RSS
    let mut procs: OMap<i64, Proc> = OMap::default();
    for w in s.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let dt = up(b) - up(a);
        if dt <= 0.0 {
            continue;
        }
        for (&pid, (comm, t, rss)) in b.procs.iter() {
            let p = procs.entry_or(pid, || Proc {
                comm: comm.clone(),
                cpu: Vec::new(),
                rss: Vec::new(),
            });
            p.rss.push(rss * page);
            if let Some(prev) = a.procs.get(&pid) {
                p.cpu
                    .push((100 * (t - prev.1)) as f64 / hz as f64 / dt / ncores as f64);
            }
        }
    }
    if let Some(sp) = sampler.filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit())) {
        procs.remove(&int10(sp));
    }

    let mem = |k: &str| -> Vec<f64> {
        s.iter()
            .filter_map(|x| x.mem.get(k))
            .map(|&v| v as f64 / 1024.0)
            .collect()
    };
    let memtotal = avg(&mem("MemTotal"));
    let avail = mem("MemAvailable");
    let free = mem("MemFree");

    let is_mmcblk_n = |d: &str| {
        d.strip_prefix("mmcblk")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    };
    let disk = s[0]
        .disk
        .keys()
        .find(|d| is_mmcblk_n(d))
        .or_else(|| s[0].disk.keys().find(|d| d.starts_with("mmcblk")))
        .cloned();
    let (mut wr_mb, mut rd_mb, mut lat, mut util, mut inflight) =
        (vec![], vec![], vec![], vec![], vec![]);
    let (mut tot_w, mut tot_wms) = (0i64, 0i64);
    if let Some(disk) = &disk {
        for w in s.windows(2) {
            let (Some(x), Some(y)) = (w[0].disk.get(disk), w[1].disk.get(disk)) else {
                continue;
            };
            let dt = up(&w[1]) - up(&w[0]);
            if dt <= 0.0 {
                continue;
            }
            // fields: reads, rmerged, rsect, rms, writes, wmerged, wsect, wms, inflight, io_ms, weighted
            let d: Vec<i64> = x.iter().zip(y).map(|(p, q)| q - p).collect();
            rd_mb.push((d[2] * 512) as f64 / MIB as f64 / dt);
            wr_mb.push((d[6] * 512) as f64 / MIB as f64 / dt);
            if d[4] > 0 {
                lat.push(d[7] as f64 / d[4] as f64);
            }
            tot_w += d[4];
            tot_wms += d[7];
            let u = (100 * d[9]) as f64 / 1000.0 / dt;
            util.push(if u < 100.0 { u } else { 100.0 });
            inflight.push(y[8]);
        }
    }

    let mut temps: BTreeMap<String, Vec<Num>> = BTreeMap::new();
    for x in &s {
        for (k, v) in &x.temp {
            if let Some(v) = v {
                temps.entry(k.clone()).or_default().push(*v);
            }
        }
    }
    let freqs: Vec<f64> = s
        .iter()
        .flat_map(|x| x.freq.iter().map(|&f| f as f64 / 1000.0))
        .collect();
    let rec: Vec<&str> = s.iter().filter_map(|x| x.rec.as_deref()).collect();
    let rec_on = rec.iter().filter(|r| **r == "1").count();
    let interval = header.get("interval");

    println!(
        "# Phase 0 measurement summary: {}\n",
        py::norm_basename(outdir)
    );
    println!(
        "- Samples: {} over {:.1} min (interval {} s), {ncores} core(s)",
        s.len(),
        dur / 60.0,
        interval.map_or("?", String::as_str)
    );
    if rec.is_empty() {
        println!("- Recording state: /tmp/rec_status not seen");
    } else {
        println!(
            "- Recording (rec_status=1): {:.0}% of samples",
            (100 * rec_on) as f64 / rec.len() as f64
        );
    }
    println!(
        "- CPU busy (all cores, excl. iowait): avg {}, p95 {}, max {}",
        f1(avg(&busy), "%"),
        f1(pct(&busy, 95.0), "%"),
        f1(fmax(&busy), "%")
    );
    println!(
        "- CPU idle: avg {}, p5 {}; iowait avg {}",
        f1(avg(&idle), "%"),
        f1(pct(&idle, 5.0), "%"),
        f1(avg(&iowait), "%")
    );
    if let (Some(lo), Some(a), Some(hi)) = (fmin(&freqs), avg(&freqs), fmax(&freqs)) {
        println!("- CPU clock: min {lo:.0} MHz, avg {a:.0} MHz, max {hi:.0} MHz");
    }
    println!(
        "- MemTotal {}; MemAvailable min {}, avg {}; MemFree min {}",
        f1(memtotal, " MB"),
        f1(fmin(&avail), " MB"),
        f1(avg(&avail), " MB"),
        f1(fmin(&free), " MB")
    );
    for k in [
        "Cached",
        "Shmem",
        "Unevictable",
        "Dirty",
        "Writeback",
        "CmaFree",
    ] {
        let v = mem(k);
        if let (Some(a), Some(m)) = (avg(&v), fmax(&v)) {
            println!("  - {k}: avg {a:.1} MB, max {m:.1} MB");
        }
    }
    if let Some(disk) = &disk {
        println!(
            "- SD ({disk}): write avg {}, max {}; read avg {}",
            f1(avg(&wr_mb), " MB/s"),
            f1(fmax(&wr_mb), " MB/s"),
            f1(avg(&rd_mb), " MB/s")
        );
        let overall = (tot_w != 0).then(|| tot_wms as f64 / tot_w as f64);
        println!(
            "  - write latency (ms per completed write): overall {}, per-interval p95 {}, max {}",
            f1(overall, ""),
            f1(pct(&lat, 95.0), ""),
            f1(fmax(&lat), "")
        );
        let infl = inflight
            .iter()
            .copied()
            .reduce(|m, x| if x > m { x } else { m });
        println!(
            "  - busy {} avg, {} max; in-flight max {}",
            f1(avg(&util), "%"),
            f1(fmax(&util), "%"),
            infl.map_or("n/a".to_string(), |v| v.to_string())
        );
    } else {
        println!("- SD: no mmcblk device in /proc/diskstats");
    }
    let iv = interval.map_or(5.0, |v| py::float(v));
    for (k, v) in &temps {
        let n = 2.max(v.len() / 4).min(v.len());
        let tail = &v[v.len() - n..];
        let span = (tail.len() - 1) as f64 * iv / 60.0;
        let rise = tail[tail.len() - 1].sub(tail[0]).f() / if 1e-9 < span { span } else { 1e-9 };
        println!(
            "- {k}: start {}, min {}, avg {:.1}, max {}; last-quarter trend {rise:+.2} °C/min",
            v[0],
            py::num_min(v),
            py::num_avg(v),
            py::num_max(v)
        );
    }
    println!("\nTop processes by CPU (% of all cores; RSS max):\n");
    println!("| pid | process | CPU avg | CPU max | RSS max |");
    println!("|---|---|---|---|---|");
    let mut ranked: Vec<(&i64, &Proc)> = procs.iter().collect();
    let key = |p: &Proc| -avg(&p.cpu).filter(|&a| a != 0.0).unwrap_or(0.0);
    ranked.sort_by(|a, b| {
        key(a.1)
            .partial_cmp(&key(b.1))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let rss_max = |p: &Proc| p.rss.iter().copied().max().unwrap_or(0);
    for (pid, p) in ranked.iter().take(12) {
        println!(
            "| {pid} | {} | {} | {} | {:.1} MB |",
            p.comm,
            f1(avg(&p.cpu), "%"),
            f1(fmax(&p.cpu), "%"),
            rss_max(p) as f64 / MIB as f64
        );
    }
    let rss_sum: i64 = procs
        .values()
        .filter(|p| !p.rss.is_empty())
        .map(rss_max)
        .sum();
    println!(
        "\nSum of process RSS (max each, shared pages counted twice): {:.1} MB",
        rss_sum as f64 / MIB as f64
    );

    // Budget check against PLAN §7
    let mut fails: Vec<&str> = Vec::new();
    let freed: Vec<&Proc> = procs
        .values()
        .filter(|p| replaced.contains(&p.comm))
        .collect();
    let freed_cpu = py::num_sum(
        &freed
            .iter()
            .map(|p| match avg(&p.cpu) {
                Some(a) if a != 0.0 => Num::Float(a),
                _ => Num::Int(0),
            })
            .collect::<Vec<_>>(),
    )
    .f();
    let freed_mem = freed
        .iter()
        .filter(|p| !p.rss.is_empty())
        .map(|p| rss_max(p))
        .sum::<i64>() as f64
        / MIB as f64;
    let head_cpu = avg(&idle).unwrap_or(0.0) + freed_cpu;
    let head_cpu_p5 = pct(&idle, 5.0).unwrap_or(0.0) + freed_cpu;
    let head_mem = fmin(&avail).unwrap_or(0.0) + freed_mem;
    println!("\n## Budget check (PLAN §7: ours < 15% CPU, < 64 MB RAM)\n");
    if !replaced.is_empty() {
        let names: Vec<&str> = replaced.iter().map(String::as_str).collect();
        println!(
            "Counting as freed (stock processes ours replace): {} -> {freed_cpu:.1}% CPU, {freed_mem:.1} MB",
            names.join(", ")
        );
    }
    let cpu_ok = head_cpu >= 25.0 && head_cpu_p5 >= 15.0;
    let mem_ok = head_mem >= 80.0;
    if idle.is_empty() {
        println!("- CPU headroom: n/a (no two samples with advancing CPU counters)");
    } else {
        println!(
            "- CPU headroom: avg {head_cpu:.1}% (need >= 25: 15 + 10 margin), p5 {head_cpu_p5:.1}% (need >= 15): {}",
            if cpu_ok { "PASS" } else { "AT RISK" }
        );
    }
    println!(
        "- RAM headroom: min MemAvailable + freed = {head_mem:.1} MB (need >= 80: 64 + 16 margin): {}",
        if mem_ok { "PASS" } else { "AT RISK" }
    );
    match temps.get("NTC") {
        Some(ntc) if !ntc.is_empty() => {
            let m = py::num_max(ntc);
            let t_ok = m.f() < 80.0;
            println!(
                "- Heat: NTC max {m} °C (need < 80; stock powers off above 84 for >10 s): {}",
                if t_ok { "PASS" } else { "FAIL" }
            );
            if !t_ok {
                fails.push("NTC");
            }
        }
        _ => println!("- Heat: NTC not sampled"),
    }
    let dirty = mem("Dirty");
    let half = dirty.len() / 2;
    if half > 0 {
        let first = avg(&dirty[..half]).unwrap_or(0.0);
        let first = if first > 1.0 { first } else { 1.0 };
        if avg(&dirty[half..]).unwrap_or(0.0) > 2.0 * first {
            println!("- SD: Dirty memory grows over the run (writes not keeping up?)");
        }
    }
    if !rec.is_empty() && rec_on < rec.len() {
        println!("- NOTE: not every sample was taken while recording");
    }
    println!(
        "\nRESULT: {} (budget lines are findings, not a pass/fail of the camera)",
        if fails.is_empty() { "DONE" } else { "FAIL" }
    );
    i32::from(!fails.is_empty())
}
