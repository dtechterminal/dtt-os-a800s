//! The preflight line: what the system under recorderd is really set to, read once at the
//! start on a thread of its own (`preflight`), logged as one `recorderd: preflight: …` line
//! and kept for status (with `detail`: `pipeline.preflight`).
//!
//! Later measurements depend on these and none of them can be seen from the car: the card's
//! I/O scheduler, the CPU clock governor and its limits, the `vm.dirty_*` write-back limits,
//! the options the card is really mounted with, the FAT cluster size, whether the kernel
//! keeps `schedstat` (the kernel threads' CPU figures are 10 ms ticks without it), what 1,000
//! clock reads cost (a syscall each without a vDSO clock), and how long a `statvfs` of the
//! card took at the start. Linux reads the whole FAT for the first one after a mount; this
//! one need not be the first (on the camera the launcher runs `df /mnt/mmc` in the background
//! before it starts recorderd, so that read is under way or done), so the figure is what
//! the start waited for the card's free space, whoever asked first.
//!
//! Beside the write-back limits the preflight says when they do not go with who paces the
//! write-back ([`paced_with_ratios`]): the card writer pacing itself while the kernel's
//! dirty limit is still a ratio of the free memory. The launcher sets the two together;
//! this is the one place that names the pair when something else started recorderd, or
//! when a comparison asked for it.
//!
//! Once the pipelines are up a second line, `recorderd: kthreads: …`, gives the scheduling
//! class and nice value of every kernel thread (the media drivers' and `mmcqd`: what a
//! user-space priority must not be put above) and the SHA-256 drivers `/proc/crypto` lists
//! (whether the SoC's hash engine is there to use).
//!
//! Everything is read from `/proc/<pid>/stat`, `/proc/mounts`, `/proc/crypto`, `/proc/sys/vm`
//! and `/sys`; nothing under `/proc/mi_modules` is opened, and no file on the card is.

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use serde_json::{Value, json};

use crate::storage::{MountEntry, parse_mounts};
use crate::sys::{StatLine, read_small};
use crate::writer::Writeback;

/// The active scheduler of a `queue/scheduler` line: the one in brackets (`noop [deadline]
/// cfq` gives `deadline`); a line without brackets names its only scheduler.
pub fn active_scheduler(line: &str) -> Option<&str> {
    let line = line.trim();
    match (line.find('['), line.find(']')) {
        (Some(a), Some(b)) if a < b => Some(&line[a + 1..b]),
        _ => line.split_whitespace().next().filter(|_| {
            // "none" and single-scheduler kernels print one word.
            line.split_whitespace().count() == 1
        }),
    }
}

/// The mount that holds `path`: the longest mount point `path` starts with (the last such
/// line: the one in effect).
pub fn mount_of<'a>(mounts: &'a [MountEntry], path: &Path) -> Option<&'a MountEntry> {
    mounts
        .iter()
        .rev()
        .filter(|m| path.starts_with(&m.dir))
        .max_by_key(|m| m.dir.components().count())
}

/// The whole disk of a partition device, as `/sys/block` names it: `/dev/mmcblk0p1` gives
/// `mmcblk0`, `/dev/sda1` gives `sda`. `None` for what is not under `/dev`.
pub fn disk_of(dev: &str) -> Option<String> {
    let name = dev.strip_prefix("/dev/")?;
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let stem = &name[..name.len() - digits];
    // mmcblk0p1, nvme0n1p2: a `p` between the disk's own number and the partition's.
    if digits > 0
        && let Some(disk) = stem.strip_suffix('p')
        && disk.ends_with(|c: char| c.is_ascii_digit())
    {
        return Some(disk.to_owned());
    }
    // mmcblk0 is a disk already; sda1 is a partition of sda.
    if name.starts_with("mmcblk") || name.starts_with("nvme") {
        return Some(name.to_owned());
    }
    Some(stem.to_owned())
}

/// The SHA-256 implementations `/proc/crypto` lists: `(driver, priority)`, highest priority
/// first (the one the kernel picks).
pub fn sha256_drivers(crypto: &str) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for block in crypto.split("\n\n") {
        let field = |key: &str| {
            block.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                (k.trim() == key).then(|| v.trim())
            })
        };
        if field("name") == Some("sha256")
            && let Some(driver) = field("driver")
        {
            let prio = field("priority").and_then(|p| p.parse().ok()).unwrap_or(0);
            out.push((driver.to_owned(), prio));
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Kernel threads of one scheduling class and priority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// `other`, `fifo`, `rr`, `batch`, `idle`.
    pub class: String,
    /// Real-time priority (0 outside the real-time classes).
    pub rt_priority: u32,
    /// Nice value.
    pub nice: i32,
    /// Thread names without their per-CPU suffix (`kworker/0:1H` is `kworker`), with how
    /// many there are, by name.
    pub names: Vec<(String, u32)>,
}

/// Kernel threads grouped by scheduling class and priority: real-time first (highest
/// priority first), then by nice value.
pub fn kthread_groups(stats: &[StatLine]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for st in stats {
        let name = st.name.split('/').next().unwrap_or(&st.name).to_owned();
        let class = st.class();
        let g = match groups
            .iter_mut()
            .find(|g| g.class == class && g.rt_priority == st.rt_priority && g.nice == st.nice)
        {
            Some(g) => g,
            None => {
                groups.push(Group {
                    class,
                    rt_priority: st.rt_priority,
                    nice: st.nice,
                    names: Vec::new(),
                });
                groups.last_mut().expect("pushed")
            }
        };
        match g.names.iter_mut().find(|n| n.0 == name) {
            Some(n) => n.1 += 1,
            None => g.names.push((name, 1)),
        }
    }
    for g in &mut groups {
        g.names.sort();
    }
    groups.sort_by(|a, b| {
        b.rt_priority
            .cmp(&a.rt_priority)
            .then_with(|| a.nice.cmp(&b.nice))
            .then_with(|| a.class.cmp(&b.class))
    });
    groups
}

/// `fifo 98: vif0_P0_MAIN, vpe0_P0_MAIN; other nice -20: kworker x4; other nice 0: …`.
pub fn kthreads_text(groups: &[Group]) -> String {
    let parts: Vec<String> = groups
        .iter()
        .map(|g| {
            let names: Vec<String> = g
                .names
                .iter()
                .map(|(n, c)| {
                    if *c == 1 {
                        n.clone()
                    } else {
                        format!("{n} x{c}")
                    }
                })
                .collect();
            let head = if g.rt_priority > 0 {
                format!("{} {}", g.class, g.rt_priority)
            } else {
                format!("{} nice {}", g.class, g.nice)
            };
            format!("{head}: {}", names.join(", "))
        })
        .collect();
    if parts.is_empty() {
        "none found".into()
    } else {
        parts.join("; ")
    }
}

/// What the preflight read. `None`: not there to read (another kernel, the host).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    /// The mount that holds the recording folder.
    pub mount: Option<MountEntry>,
    /// The disk under it (`mmcblk0`).
    pub disk: Option<String>,
    /// Its `queue/scheduler` line as the kernel prints it (`noop [deadline] cfq`).
    pub scheduler: Option<String>,
    /// `scaling_governor`.
    pub governor: Option<String>,
    /// `scaling_min_freq`, `scaling_max_freq`, `cpuinfo_min_freq`, `cpuinfo_max_freq`,
    /// `scaling_cur_freq`, kHz.
    pub khz: [Option<u64>; 5],
    /// `vm.dirty_ratio`, `dirty_background_ratio`, `dirty_bytes`, `dirty_background_bytes`,
    /// `dirty_expire_centisecs`, `dirty_writeback_centisecs`.
    pub vm: [Option<u64>; 6],
    /// The card's block size (the FAT cluster size), total and free bytes.
    pub statvfs: Option<(u64, u64, u64)>,
    /// Why the `statvfs` failed.
    pub statvfs_error: Option<String>,
    /// How long that `statvfs`, made at the start, took, milliseconds.
    pub statvfs_at_start_ms: f64,
    /// Whether the kernel keeps `/proc/<pid>/schedstat`.
    pub schedstat: bool,
    /// What 1,000 reads of the monotonic clock took, microseconds.
    pub clock_1000_us: u64,
}

const VM: [&str; 6] = [
    "dirty_ratio",
    "dirty_background_ratio",
    "dirty_bytes",
    "dirty_background_bytes",
    "dirty_expire_centisecs",
    "dirty_writeback_centisecs",
];

const KHZ: [&str; 5] = [
    "scaling_min_freq",
    "scaling_max_freq",
    "cpuinfo_min_freq",
    "cpuinfo_max_freq",
    "scaling_cur_freq",
];

fn read_trim(path: &str) -> Option<String> {
    let mut buf = [0u8; 256];
    read_small(path, &mut buf).map(|s| s.trim().to_owned())
}

/// The kernel's write-back limits as they are now: `vm.dirty_ratio`,
/// `dirty_background_ratio`, `dirty_bytes`, `dirty_background_bytes`,
/// `dirty_expire_centisecs`, `dirty_writeback_centisecs` (six small reads of `/proc/sys/vm`).
/// Of each ratio and its bytes the kernel keeps one: writing one sets the other to 0.
pub fn read_vm() -> [Option<u64>; 6] {
    VM.map(|k| read_trim(&format!("/proc/sys/vm/{k}")).and_then(|v| v.parse().ok()))
}

/// [`read_vm`]'s values by name, for status (`null`: not there to read).
pub fn vm_json(vm: &[Option<u64>; 6]) -> Value {
    let vm: serde_json::Map<String, Value> = VM
        .iter()
        .zip(vm)
        .map(|(k, v)| ((*k).to_owned(), json!(v)))
        .collect();
    Value::Object(vm)
}

/// The line for a card writer that paces its write-back while the kernel's dirty limit is a
/// ratio (`vm.dirty_bytes` reads 0), without the `recorderd: ` in front; `None` for every
/// other pair, and where the limits cannot be read.
///
/// The pacing is meant to run with small limits in bytes (the launcher's 2 MiB and 6 MiB):
/// recorderd then has 2 MiB of at most about 6 on their way to the card. With a ratio the
/// limit is a share of the free memory, tens of megabytes that any other program may fill
/// ahead of those 2 MiB. README "Write-back paced by the card writer" expects this pair to
/// do worst under load; it is there to be measured (`vm_dirty=ratio`), not used.
pub fn paced_with_ratios(writeback: Writeback, vm: &[Option<u64>; 6]) -> Option<String> {
    if writeback != Writeback::Paced || vm[2] != Some(0) {
        return None;
    }
    Some(format!(
        "write-back paced with the kernel's dirty limit as a ratio (vm.dirty_ratio {}, \
         vm.dirty_background_ratio {}, vm.dirty_bytes 0): other programs' dirty pages may \
         fill it ahead of the recorder's; the pair expected to do worst under load \
         (vm_dirty=ratio asks for it; the launcher's default is 2 MiB and 6 MiB)",
        or_q(&vm[0]),
        or_q(&vm[1]),
    ))
}

fn or_q<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map_or_else(|| "?".into(), T::to_string)
}

impl Facts {
    /// Reads everything for the recording folder `sd`. The `statvfs` comes first, so its time
    /// is the start's own wait for the card (it is not always the first `statvfs` of the
    /// mount: the module docs).
    pub fn collect(sd: &Path) -> Self {
        let t = Instant::now();
        let space = crate::sys::statvfs_block(sd);
        let statvfs_at_start_ms = t.elapsed().as_secs_f64() * 1000.0;
        let mounts = std::fs::read_to_string("/proc/mounts")
            .map(|m| parse_mounts(&m))
            .unwrap_or_default();
        let mount = mount_of(&mounts, sd).cloned();
        let disk = mount.as_ref().and_then(|m| disk_of(&m.dev));
        let scheduler = disk
            .as_ref()
            .and_then(|d| read_trim(&format!("/sys/block/{d}/queue/scheduler")));
        let cpufreq = crate::sampler::CPUFREQ;
        let num = |p: String| read_trim(&p).and_then(|v| v.parse().ok());
        let t = Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(Instant::now());
        }
        let clock_1000_us = t.elapsed().as_micros() as u64;
        Self {
            mount,
            disk,
            scheduler,
            governor: read_trim(&format!("{cpufreq}/scaling_governor")),
            khz: KHZ.map(|k| num(format!("{cpufreq}/{k}"))),
            vm: read_vm(),
            statvfs_error: space.as_ref().err().map(ToString::to_string),
            statvfs: space.ok().map(|(total, free, block)| (block, total, free)),
            statvfs_at_start_ms,
            schedstat: Path::new("/proc/self/schedstat").exists(),
            clock_1000_us,
        }
    }

    /// The log line, without the `recorderd: ` in front. The scheduler line, the governor and
    /// the mount's device, type and options are given as the kernel prints them.
    pub fn line(&self) -> String {
        let card = match &self.mount {
            Some(m) => format!(
                "{} on {} {} ({})",
                m.dev,
                m.dir.display(),
                m.fstype,
                m.options
            ),
            None => "mount ?".into(),
        };
        let space = match (&self.statvfs, &self.statvfs_error) {
            (Some((block, ..)), _) => format!("cluster {block} B"),
            (None, Some(e)) => format!("statvfs failed: {e}"),
            (None, None) => "cluster ?".into(),
        };
        let vm: Vec<String> = VM
            .iter()
            .zip(&self.vm)
            .map(|(k, v)| format!("{k} {}", or_q(v)))
            .collect();
        format!(
            "preflight: card {card}, {space}, statvfs at start {:.1} ms; scheduler {} \"{}\"; cpufreq {} {}-{} kHz (hardware {}-{}, now {}); vm {}; schedstat {}; 1000 clock reads {} us",
            self.statvfs_at_start_ms,
            or_q(&self.disk),
            or_q(&self.scheduler),
            or_q(&self.governor),
            or_q(&self.khz[0]),
            or_q(&self.khz[1]),
            or_q(&self.khz[2]),
            or_q(&self.khz[3]),
            or_q(&self.khz[4]),
            vm.join(" "),
            if self.schedstat { "yes" } else { "no" },
            self.clock_1000_us,
        )
    }

    /// JSON for status (`pipeline.preflight`).
    pub fn json(&self) -> Value {
        let vm = vm_json(&self.vm);
        let khz: serde_json::Map<String, Value> = KHZ
            .iter()
            .zip(&self.khz)
            .map(|(k, v)| ((*k).to_owned(), json!(v)))
            .collect();
        json!({
            "line": format!("recorderd: {}", self.line()),
            "card": {
                "dev": self.mount.as_ref().map(|m| m.dev.clone()),
                "dir": self.mount.as_ref().map(|m| m.dir.display().to_string()),
                "fstype": self.mount.as_ref().map(|m| m.fstype.clone()),
                "options": self.mount.as_ref().map(|m| m.options.clone()),
                "cluster_bytes": self.statvfs.map(|s| s.0),
                "total_bytes": self.statvfs.map(|s| s.1),
                "free_bytes": self.statvfs.map(|s| s.2),
                "statvfs_at_start_ms": (self.statvfs_at_start_ms * 10.0).round() / 10.0,
                "statvfs_error": self.statvfs_error,
            },
            "scheduler": {
                "disk": self.disk,
                "line": self.scheduler,
                "active": self.scheduler.as_deref().and_then(active_scheduler),
            },
            "cpufreq": {"governor": self.governor, "khz": khz},
            "vm": vm,
            "schedstat": self.schedstat,
            "clock_1000_us": self.clock_1000_us,
        })
    }
}

/// The second part, once the pipelines are up: `(line, JSON fields)`.
fn kernel_part() -> (String, Value) {
    let groups = kthread_groups(&crate::sys::kernel_thread_stats());
    let sha = std::fs::read_to_string("/proc/crypto")
        .map(|c| sha256_drivers(&c))
        .ok();
    let sha_text = match &sha {
        None => "/proc/crypto not readable".to_owned(),
        Some(v) if v.is_empty() => "none".to_owned(),
        Some(v) => v
            .iter()
            .map(|(d, p)| format!("{d} ({p})"))
            .collect::<Vec<_>>()
            .join(", "),
    };
    let line = format!(
        "kthreads: {}; sha256 in /proc/crypto: {sha_text}",
        kthreads_text(&groups)
    );
    let list: Vec<Value> = groups
        .iter()
        .map(|g| {
            let names: serde_json::Map<String, Value> =
                g.names.iter().map(|(n, c)| (n.clone(), json!(c))).collect();
            json!({"class": g.class, "rt_priority": g.rt_priority, "nice": g.nice,
                   "names": names})
        })
        .collect();
    let fields = json!({
        "kthreads": list,
        "sha256_drivers": sha.map(|v| v.into_iter()
            .map(|(d, p)| json!({"driver": d, "priority": p})).collect::<Vec<_>>()),
        "kthreads_line": format!("recorderd: {line}"),
    });
    (line, fields)
}

/// Where the preflight's result is kept for status.
pub type Report = Arc<Mutex<Option<Value>>>;

/// The running preflight.
pub struct Preflight {
    report: Report,
    go: Option<mpsc::Sender<()>>,
}

impl Preflight {
    /// Starts the `preflight` thread for the recording folder `sd`: it reads the facts, logs
    /// the line (and [`paced_with_ratios`] for `writeback`, when that is the pair), then
    /// waits for [`Preflight::pipelines_up`] and logs the kernel threads. A thread that does
    /// not start is logged; recording does not depend on it.
    pub fn start(sd: &Path, writeback: Writeback) -> Self {
        let report: Report = Arc::default();
        let (go, wait) = mpsc::channel::<()>();
        let (sd, out) = (sd.to_owned(), report.clone());
        let spawned = std::thread::Builder::new()
            .name("preflight".into())
            .spawn(move || {
                let facts = Facts::collect(&sd);
                eprintln!("recorderd: {}", facts.line());
                let mut json = facts.json();
                // `null` unless the card writer paces under a ratio.
                let note = paced_with_ratios(writeback, &facts.vm);
                if let Some(n) = &note {
                    eprintln!("recorderd: {n}");
                }
                json["writeback_note"] = json!(note.map(|n| format!("recorderd: {n}")));
                *out.lock().expect("preflight") = Some(json);
                // Ends here if the start failed before the pipelines came up.
                if wait.recv().is_err() {
                    return;
                }
                let (line, fields) = kernel_part();
                eprintln!("recorderd: {line}");
                if let Some(Value::Object(m)) = out.lock().expect("preflight").as_mut()
                    && let Value::Object(f) = fields
                {
                    m.extend(f);
                }
            });
        if let Err(e) = spawned {
            eprintln!("recorderd: preflight thread: {e} (no preflight line)");
        }
        Self {
            report,
            go: Some(go),
        }
    }

    /// The pipelines are up: the media drivers' kernel threads exist now.
    pub fn pipelines_up(&mut self) {
        if let Some(go) = self.go.take() {
            let _ = go.send(());
        }
    }

    /// Where the result is kept ([`crate::engine::Engine::set_preflight`]).
    pub fn report(&self) -> Report {
        self.report.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_scheduler_is_the_one_in_brackets() {
        assert_eq!(active_scheduler("noop [deadline] cfq\n"), Some("deadline"));
        assert_eq!(active_scheduler("[noop] deadline cfq"), Some("noop"));
        assert_eq!(active_scheduler("none\n"), Some("none"));
        assert_eq!(active_scheduler("noop deadline cfq"), None);
        assert_eq!(active_scheduler(""), None);
    }

    #[test]
    fn the_card_mount_is_found_for_a_folder_on_it() {
        let mounts = parse_mounts(
            "rootfs / rootfs rw 0 0\n\
             /dev/mtdblock6 /data jffs2 rw,relatime 0 0\n\
             /dev/mmcblk0p1 /mnt/mmc vfat rw,noatime,nodiratime,fmask=0022,dmask=0022,codepage=437,iocharset=utf8,shortname=mixed,errors=remount-ro 0 0\n",
        );
        // The lab recorder records in a folder on the card; the release in the card's root.
        for sd in ["/mnt/mmc/dtt-test/lab-recorder", "/mnt/mmc"] {
            let m = mount_of(&mounts, Path::new(sd)).unwrap();
            assert_eq!(
                (m.dev.as_str(), m.fstype.as_str()),
                ("/dev/mmcblk0p1", "vfat")
            );
            assert!(m.options.starts_with("rw,noatime,nodiratime,fmask=0022"));
            assert_eq!(disk_of(&m.dev).as_deref(), Some("mmcblk0"));
        }
        assert_eq!(
            mount_of(&mounts, Path::new("/tmp/x")).map(|m| m.fstype.as_str()),
            Some("rootfs")
        );
        assert_eq!(disk_of("/dev/mmcblk0").as_deref(), Some("mmcblk0"));
        assert_eq!(disk_of("/dev/sda1").as_deref(), Some("sda"));
        assert_eq!(disk_of("/dev/nvme0n1p2").as_deref(), Some("nvme0n1"));
        assert_eq!(disk_of("tmpfs"), None);
    }

    #[test]
    fn the_line_gives_the_kernel_s_own_words() {
        let f = Facts {
            mount: Some(MountEntry {
                dev: "/dev/mmcblk0p1".into(),
                dir: "/mnt/mmc".into(),
                fstype: "vfat".into(),
                options: "rw,noatime,errors=remount-ro".into(),
            }),
            disk: Some("mmcblk0".into()),
            scheduler: Some("noop [deadline] cfq".into()),
            governor: Some("ondemand".into()),
            khz: [
                Some(400_000),
                Some(1_200_000),
                Some(400_000),
                Some(1_200_000),
                Some(1_008_000),
            ],
            vm: [Some(20), Some(10), Some(0), Some(0), Some(3000), Some(500)],
            statvfs: Some((32_768, 127_000_000_000, 90_000_000_000)),
            statvfs_error: None,
            statvfs_at_start_ms: 3512.44,
            schedstat: true,
            clock_1000_us: 143,
        };
        assert_eq!(
            f.line(),
            "preflight: card /dev/mmcblk0p1 on /mnt/mmc vfat (rw,noatime,errors=remount-ro), cluster 32768 B, statvfs at start 3512.4 ms; scheduler mmcblk0 \"noop [deadline] cfq\"; cpufreq ondemand 400000-1200000 kHz (hardware 400000-1200000, now 1008000); vm dirty_ratio 20 dirty_background_ratio 10 dirty_bytes 0 dirty_background_bytes 0 dirty_expire_centisecs 3000 dirty_writeback_centisecs 500; schedstat yes; 1000 clock reads 143 us"
        );
        let j = f.json();
        assert_eq!(j["scheduler"]["active"], "deadline");
        assert_eq!(j["card"]["cluster_bytes"], 32_768);
        assert_eq!(j["card"]["statvfs_at_start_ms"], 3512.4);
        assert!(j["card"].get("first_statvfs_ms").is_none());
        assert_eq!(j["card"]["options"], "rw,noatime,errors=remount-ro");
        assert_eq!(j["cpufreq"]["khz"]["scaling_max_freq"], 1_200_000);
        assert_eq!(j["vm"]["dirty_expire_centisecs"], 3000);
        // Nothing to read (the host): question marks, no panic.
        let none = Facts::default().line();
        assert!(none.contains("card mount ?, cluster ?") && none.contains("cpufreq ? ?-? kHz"));
    }

    #[test]
    fn collecting_on_this_host_gives_a_line() {
        let f = Facts::collect(&std::env::temp_dir());
        assert!(f.line().starts_with("preflight: card "));
        assert!(f.statvfs.is_some(), "{:?}", f.statvfs_error);
        assert!(
            f.json()["line"]
                .as_str()
                .unwrap()
                .starts_with("recorderd: preflight: ")
        );
        let (line, fields) = kernel_part();
        assert!(line.starts_with("kthreads: "));
        assert!(fields["kthreads"].is_array());
    }

    /// The review of S15: a card writer that paces while the kernel's limit is a ratio ran
    /// without a word about it. Said for that pair, and for no other.
    #[test]
    fn pacing_under_a_ratio_is_said_and_no_other_pair_is() {
        // rcS's ratios: dirty_ratio, dirty_background_ratio, dirty_bytes,
        // dirty_background_bytes, then the two times.
        let ratios = [Some(20), Some(5), Some(0), Some(0), Some(3000), Some(500)];
        // The launcher's bytes: writing them sets the ratios to 0.
        let bytes = [
            Some(0),
            Some(0),
            Some(6 << 20),
            Some(2 << 20),
            Some(3000),
            Some(500),
        ];
        let note = paced_with_ratios(Writeback::Paced, &ratios).unwrap();
        assert!(
            note.starts_with("write-back paced with the kernel's dirty limit as a ratio"),
            "{note}"
        );
        assert!(
            note.contains("vm.dirty_ratio 20, vm.dirty_background_ratio 5, vm.dirty_bytes 0"),
            "{note}"
        );
        assert_eq!(paced_with_ratios(Writeback::Paced, &bytes), None);
        assert_eq!(paced_with_ratios(Writeback::Kernel, &ratios), None);
        assert_eq!(paced_with_ratios(Writeback::Kernel, &bytes), None);
        // Nothing to read (the host): nothing is claimed.
        assert_eq!(paced_with_ratios(Writeback::Paced, &[None; 6]), None);
    }

    #[test]
    fn kernel_threads_are_grouped_by_class_and_priority() {
        let st = |name: &str, nice, rt_priority, policy| StatLine {
            name: name.into(),
            ppid: 2,
            minflt: 0,
            majflt: 0,
            ticks: 0,
            nice,
            rt_priority,
            policy,
        };
        let g = kthread_groups(&[
            st("kworker/0:1", 0, 0, 0),
            st("mmcqd/0", 0, 0, 0),
            st("kworker/1:0", 0, 0, 0),
            st("kworker/0:1H", -20, 0, 0),
            st("vpe0_P0_MAIN", 0, 98, 1),
            st("vif0_P0_MAIN", 0, 98, 1),
            st("irq/60-sdmmc", 0, 50, 1),
        ]);
        assert_eq!(
            kthreads_text(&g),
            "fifo 98: vif0_P0_MAIN, vpe0_P0_MAIN; fifo 50: irq; other nice -20: kworker; other nice 0: kworker x2, mmcqd"
        );
        assert_eq!(kthreads_text(&[]), "none found");
    }

    #[test]
    fn sha256_drivers_are_read_from_proc_crypto() {
        let crypto = "name         : sha256\ndriver       : sha256-generic\nmodule       : kernel\npriority     : 100\nrefcnt       : 1\nselftest     : passed\ntype         : shash\n\n\
                      name         : sha256\ndriver       : infinity-sha256\nmodule       : kernel\npriority     : 400\ntype         : ahash\n\n\
                      name         : sha224\ndriver       : sha224-generic\npriority     : 100\n\n\
                      name         : cbc(aes)\ndriver       : cbc-aes-infinity\npriority     : 400\n";
        assert_eq!(
            sha256_drivers(crypto),
            vec![
                ("infinity-sha256".to_owned(), 400),
                ("sha256-generic".to_owned(), 100)
            ]
        );
        assert!(sha256_drivers("").is_empty());
    }
}
