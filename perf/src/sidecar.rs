//! Phase 1 telemetry sidecars next to the recorder's clips (dtt-core `telemetry`).
//!
//! The stock recorder does not tell anyone when a clip starts, so the daemon watches the
//! recording folders: a new video file with an unseen time-and-index key starts a clip; the same
//! key under another name (a lock moves `NO…` in `Normal` to `EV…` in `Event`) moves the clip.
//! A clip ends when the next starts or when its file stops growing for [`END_AFTER_MS`].
//! Records are kept in a short ring, so a sidecar starts with the fixes from just before the
//! clip's first frame even though the file is noticed a little later.
//!
//! The recorder's loop deletion does not know about sidecars, so [`Sidecars::cleanup`] removes
//! the ones whose clip has gone. camweb's delete removes them with the clip's last file.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use dtt_core::media::{Camera, Category, ClipName};
use dtt_core::performance::ClipRange;
use dtt_core::telemetry::{
    self, AccelInfo, GpsInfo, Header, Mark, Record, Writer, clip_key, local_ms,
};

/// A clip whose file has not grown for this long has ended (recording stopped).
pub const END_AFTER_MS: i64 = 5000;
/// Fixes before the first frame kept in a new sidecar.
pub const LEAD_MS: i64 = 1000;
/// A file noticed more than this after the time in its name is not a new clip (an old clip that
/// was moved, or the scan at start).
pub const NEW_WITHIN_MS: i64 = 120_000;
/// Sidecars younger than this are never removed by the cleanup.
pub const CLEANUP_MIN_AGE: Duration = Duration::from_secs(600);
/// Categories with video clips.
pub const VIDEO_CATEGORIES: [Category; 4] = [
    Category::Normal,
    Category::Event,
    Category::Parking,
    Category::Lapse,
];

/// One clip as seen by the tracker.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipSpan {
    /// Clip id.
    pub id: String,
    /// Time-and-index key.
    pub key: String,
    /// Camera local ms of the first frame.
    pub start_ms: i64,
    /// `created` or `name`.
    pub source: &'static str,
    /// Camera local ms where the clip ended (next clip's start, or the last growth).
    pub end_ms: Option<i64>,
    /// The recording to watch for growth, relative to the SD root.
    pub file: String,
}

/// What a new file meant.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipEvent {
    /// A new clip started.
    Started(ClipSpan),
    /// A known clip got a new id.
    Moved {
        /// Old id.
        from: String,
        /// New id.
        to: String,
    },
}

/// The recent clips.
#[derive(Debug, Default)]
pub struct Tracker {
    spans: VecDeque<ClipSpan>,
}

impl Tracker {
    /// A recording file appeared in `cat`'s folder for `camera` at camera local ms `seen_ms`.
    pub fn on_file(
        &mut self,
        cat: Category,
        camera: Camera,
        name: &str,
        seen_ms: i64,
    ) -> Option<ClipEvent> {
        let c = ClipName::parse(name).ok()?;
        if c.media_kind() != "video" || c.camera != camera {
            return None;
        }
        let base = c.base();
        let id = format!("{}/{base}", cat.folder());
        let key = clip_key(&base)?.to_string();
        let file = format!("{}/{}/{name}", cat.folder(), camera.folder());
        if let Some(s) = self.spans.iter_mut().find(|s| s.key == key) {
            if s.id == id {
                return None;
            }
            let from = std::mem::replace(&mut s.id, id.clone());
            s.file = file;
            return Some(ClipEvent::Moved { from, to: id });
        }
        let name_ms = local_ms(&c.local_time);
        if seen_ms - name_ms > NEW_WITHIN_MS || seen_ms < name_ms - 5000 {
            return None;
        }
        if self
            .spans
            .back()
            .is_some_and(|s| name_ms < s.start_ms - 2000)
        {
            return None;
        }
        let (start_ms, source) = if (0..3000).contains(&(seen_ms - name_ms)) {
            (seen_ms, "created")
        } else {
            (name_ms, "name")
        };
        if let Some(prev) = self.spans.back_mut()
            && prev.end_ms.is_none()
        {
            prev.end_ms = Some(start_ms);
        }
        let span = ClipSpan {
            id,
            key,
            start_ms,
            source,
            end_ms: None,
            file,
        };
        self.spans.push_back(span.clone());
        while self.spans.len() > 64 {
            self.spans.pop_front();
        }
        Some(ClipEvent::Started(span))
    }

    /// The current clip ended at `at_ms`.
    pub fn end(&mut self, at_ms: i64) {
        if let Some(s) = self.spans.back_mut()
            && s.end_ms.is_none()
        {
            s.end_ms = Some(at_ms);
        }
    }

    /// The clip being recorded.
    pub fn current(&self) -> Option<&ClipSpan> {
        self.spans.back().filter(|s| s.end_ms.is_none())
    }

    /// The clip containing camera local ms `t`.
    pub fn at(&self, t: i64) -> Option<&ClipSpan> {
        self.spans
            .iter()
            .rev()
            .find(|s| s.start_ms <= t && s.end_ms.is_none_or(|e| t < e))
    }

    /// The pieces of clips between camera local ms `from` and `to`; `result_t0_ms` is the
    /// result's start on the same clock.
    pub fn ranges(&self, from: i64, to: i64, result_t0_ms: i64, now_ms: i64) -> Vec<ClipRange> {
        let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
        self.spans
            .iter()
            .filter_map(|s| {
                let end = s.end_ms.unwrap_or(now_ms.max(to));
                let a = from.max(s.start_ms);
                let b = to.min(end);
                (b > a).then(|| ClipRange {
                    clip_id: s.id.clone(),
                    clip_from_s: r3((a - s.start_ms) as f64 / 1000.0),
                    clip_to_s: r3((b - s.start_ms) as f64 / 1000.0),
                    result_from_s: r3((a - result_t0_ms) as f64 / 1000.0),
                })
            })
            .collect()
    }
}

/// Sidecar writing for the recorder's clips.
pub struct Sidecars {
    sd: PathBuf,
    writer: Writer,
    tracker: Tracker,
    ring: VecDeque<Record>,
    accel: Option<AccelInfo>,
    receiver: Option<String>,
    growth: Option<(u64, i64)>,
    /// Write errors since start (diagnostics).
    pub errors: u64,
}

impl Sidecars {
    /// Sidecars under the SD root `sd`.
    pub fn new(sd: &Path, accel: Option<AccelInfo>, receiver: Option<String>) -> Sidecars {
        Sidecars {
            sd: sd.to_path_buf(),
            writer: Writer::new(sd),
            tracker: Tracker::default(),
            ring: VecDeque::new(),
            accel,
            receiver,
            growth: None,
            errors: 0,
        }
    }

    /// The tracker.
    pub fn tracker(&self) -> &Tracker {
        &self.tracker
    }

    /// The sidecar being written, relative to the SD root.
    pub fn current(&self) -> Option<&str> {
        self.writer.current()
    }

    fn io(&mut self, r: io::Result<()>) {
        if r.is_err() {
            self.errors += 1;
        }
    }

    /// A recording file appeared; `rate_hz` is the current fix rate.
    pub fn on_file(&mut self, cat: Category, cam: Camera, name: &str, seen_ms: i64, rate_hz: f64) {
        match self.tracker.on_file(cat, cam, name, seen_ms) {
            Some(ClipEvent::Started(s)) => {
                let h = Header::new(
                    &s.id,
                    s.start_ms,
                    s.source,
                    "perfd",
                    GpsInfo {
                        receiver: self.receiver.clone(),
                        rate_hz: (rate_hz * 2.0).round() / 2.0,
                    },
                    self.accel.clone(),
                );
                let backlog: Vec<Record> = self
                    .ring
                    .iter()
                    .filter(|r| r.local_ms() >= s.start_ms - LEAD_MS)
                    .copied()
                    .collect();
                self.growth = None;
                let r = self.writer.start(&h, &backlog);
                self.io(r);
            }
            Some(ClipEvent::Moved { from, to }) => {
                let cur = self.tracker.current().is_some_and(|s| s.id == to);
                let r = if cur && self.writer.current().is_some() {
                    self.writer.retarget(&to)
                } else {
                    move_sidecar(&self.sd, &from, &to)
                };
                self.io(r);
            }
            None => {}
        }
    }

    /// A fix's record.
    pub fn on_record(&mut self, r: &Record) {
        self.ring.push_back(*r);
        while self
            .ring
            .front()
            .is_some_and(|f| r.local_ms() - f.local_ms() > 10_000)
        {
            self.ring.pop_front();
        }
        if self.tracker.current().is_some() {
            let res = self.writer.push(r);
            self.io(res);
        }
    }

    /// A fused sample (written while a clip is open).
    pub fn on_fused(&mut self, p: &crate::fusion::FusedPt) {
        if self.tracker.current().is_some() {
            let r = self.writer.push_fused(&telemetry::Fused {
                t_ms: (p.t * 1000.0).round() as i64,
                speed_mps: p.v,
                g_long: p.g_long,
                g_lat: p.g_lat,
            });
            self.io(r);
        }
    }

    /// Writes buffered lines to the card now (a pending shutdown).
    pub fn flush(&mut self) {
        let r = self.writer.flush();
        self.io(r);
    }

    /// Once a second: flushes, and ends the clip when its file stopped growing.
    pub fn tick(&mut self, now_ms: i64) {
        let r = self.writer.flush();
        self.io(r);
        let Some(cur) = self.tracker.current() else {
            return;
        };
        let size = fs::metadata(self.sd.join(&cur.file)).map(|m| m.len()).ok();
        match (size, self.growth) {
            (Some(n), Some((m, _))) if n != m => self.growth = Some((n, now_ms)),
            (Some(n), None) => self.growth = Some((n, now_ms)),
            (None, None) => self.growth = Some((0, now_ms)),
            (_, Some((_, since))) if now_ms - since >= END_AFTER_MS => {
                self.tracker.end(since);
                self.growth = None;
                let r = self.writer.close();
                self.io(r);
            }
            _ => {}
        }
    }

    /// Writes a mark into the sidecar of the clip that contains it.
    pub fn mark(&mut self, m: &Mark, offset_ms: i64) {
        let Some(s) = self.tracker.at(m.t_ms + offset_ms) else {
            return;
        };
        let Some(rel) = telemetry::sidecar_path_for_id(&s.id) else {
            return;
        };
        let r = self.writer.mark(&rel, m);
        self.io(r);
    }

    /// Clip pieces for a result from GPS second `t_from` to `t_to`, starting at `t0`.
    pub fn ranges(
        &self,
        t_from: f64,
        t_to: f64,
        t0: f64,
        offset_ms: i64,
        now_ms: i64,
    ) -> Vec<ClipRange> {
        let l = |t: f64| (t * 1000.0).round() as i64 + offset_ms;
        self.tracker.ranges(l(t_from), l(t_to), l(t0), now_ms)
    }

    /// Closes the open sidecar.
    pub fn close(&mut self) {
        let r = self.writer.close();
        self.io(r);
    }

    /// Removes sidecars whose clip is gone from every category (older than
    /// [`CLEANUP_MIN_AGE`]). Returns how many went.
    pub fn cleanup(&self) -> usize {
        cleanup(&self.sd, self.writer.current())
    }
}

fn move_sidecar(sd: &Path, from: &str, to: &str) -> io::Result<()> {
    let (Some(a), Some(b)) = (
        telemetry::sidecar_path_for_id(from),
        telemetry::sidecar_path_for_id(to),
    ) else {
        return Ok(());
    };
    let (a, b) = (sd.join(a), sd.join(b));
    if !a.exists() {
        return Ok(());
    }
    if let Some(d) = b.parent() {
        fs::create_dir_all(d)?;
    }
    fs::rename(a, b)
}

/// See [`Sidecars::cleanup`].
pub fn cleanup(sd: &Path, keep: Option<&str>) -> usize {
    let mut keys = HashSet::new();
    for cat in VIDEO_CATEGORIES {
        for cam in [Camera::Front, Camera::Rear] {
            let dir = sd.join(cat.folder()).join(cam.folder());
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                if let Some(c) = e.file_name().to_str().and_then(|n| ClipName::parse(n).ok())
                    && let Some(k) = clip_key(&c.base())
                {
                    keys.insert(k.to_string());
                }
            }
        }
    }
    let now = SystemTime::now();
    let mut n = 0;
    for cat in VIDEO_CATEGORIES {
        let dir = sd.join(cat.folder()).join(telemetry::DIR);
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let Some(base) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else {
                continue;
            };
            let rel = format!(
                "{}/{}/{}",
                cat.folder(),
                telemetry::DIR,
                name.to_string_lossy()
            );
            if keep == Some(rel.as_str()) || clip_key(base).is_some_and(|k| keys.contains(k)) {
                continue;
            }
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= CLEANUP_MIN_AGE);
            if old && fs::remove_file(e.path()).is_ok() {
                n += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::telemetry::parse_local_ms;

    fn ms(s: &str) -> i64 {
        parse_local_ms(s).unwrap()
    }

    fn rec(local: i64) -> Record {
        Record {
            t_ms: local - 3_600_000,
            offset_ms: 3_600_000,
            fix: 3,
            speed_mps: Some(5.0),
            ..Default::default()
        }
    }

    #[test]
    fn tracker_starts_moves_and_ranges() {
        let mut t = Tracker::default();
        let n = "NO20261218-100000-000007F.mp4";
        let e = t.on_file(
            Category::Normal,
            Camera::Front,
            n,
            ms("2026-12-18T10:00:00.400"),
        );
        let Some(ClipEvent::Started(s)) = e else {
            panic!("{e:?}")
        };
        assert_eq!(
            (s.source, s.start_ms),
            ("created", ms("2026-12-18T10:00:00.400"))
        );
        // The rear file of the same clip: nothing new.
        assert_eq!(
            t.on_file(
                Category::Normal,
                Camera::Rear,
                "NO20261218-100000-000007B.mp4",
                ms("2026-12-18T10:00:00.500")
            ),
            None
        );
        // Wrong folder for the camera letter: ignored.
        assert_eq!(
            t.on_file(
                Category::Normal,
                Camera::Rear,
                "NO20261218-100100-000008F.mp4",
                0
            ),
            None
        );
        // Locked: moved to Event.
        assert_eq!(
            t.on_file(
                Category::Event,
                Camera::Front,
                "EV20261218-100000-000007F.mp4",
                ms("2026-12-18T10:00:20")
            ),
            Some(ClipEvent::Moved {
                from: "Normal/NO20261218-100000-000007".into(),
                to: "Event/EV20261218-100000-000007".into()
            })
        );
        // Next clip, noticed 5 s late: name time.
        let e = t.on_file(
            Category::Normal,
            Camera::Front,
            "NO20261218-100100-000008F.mp4",
            ms("2026-12-18T10:01:05"),
        );
        let Some(ClipEvent::Started(s2)) = e else {
            panic!()
        };
        assert_eq!(
            (s2.source, s2.start_ms),
            ("name", ms("2026-12-18T10:01:00"))
        );
        // An old clip appearing (copied back, scan): not a clip start.
        assert_eq!(
            t.on_file(
                Category::Normal,
                Camera::Front,
                "NO20261217-100100-000003F.mp4",
                ms("2026-12-18T10:01:06")
            ),
            None
        );
        let r = t.ranges(
            ms("2026-12-18T10:00:50"),
            ms("2026-12-18T10:01:10"),
            ms("2026-12-18T10:00:52"),
            ms("2026-12-18T10:01:20"),
        );
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].clip_id, "Event/EV20261218-100000-000007");
        assert_eq!(
            (r[0].clip_from_s, r[0].clip_to_s, r[0].result_from_s),
            (49.6, 59.6, -2.0)
        );
        assert_eq!(
            (r[1].clip_from_s, r[1].clip_to_s, r[1].result_from_s),
            (0.0, 10.0, 8.0)
        );
        assert_eq!(
            t.at(ms("2026-12-18T10:00:30")).unwrap().key,
            "20261218-100000-000007"
        );
    }

    #[test]
    fn sidecars_write_follow_end_and_clean() {
        let sd = std::env::temp_dir().join(format!("perf-sidecar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&sd);
        fs::create_dir_all(sd.join("Normal/Front")).unwrap();
        fs::create_dir_all(sd.join("Event/Front")).unwrap();
        let mut s = Sidecars::new(&sd, None, Some("URANUS5".into()));
        let t0 = ms("2026-12-18T10:00:00");
        for i in 0..30 {
            s.on_record(&rec(t0 - 3000 + i * 100));
        }
        let name = "NO20261218-100000-000007F.mp4";
        fs::write(sd.join("Normal/Front").join(name), b"x").unwrap();
        s.on_file(Category::Normal, Camera::Front, name, t0 + 200, 10.0);
        assert_eq!(
            s.current(),
            Some("Normal/.tlm/NO20261218-100000-000007.jsonl")
        );
        for i in 0..10 {
            s.on_record(&rec(t0 + i * 100));
        }
        s.mark(
            &Mark {
                mark: "test_start".into(),
                t_ms: t0 + 500 - 3_600_000,
                result_id: None,
                lap: None,
                time_s: None,
                label: None,
            },
            3_600_000,
        );
        s.tick(t0 + 1000);
        // Locked into Event.
        fs::rename(
            sd.join("Normal/Front").join(name),
            sd.join("Event/Front/EV20261218-100000-000007F.mp4"),
        )
        .unwrap();
        s.on_file(
            Category::Event,
            Camera::Front,
            "EV20261218-100000-000007F.mp4",
            t0 + 1500,
            10.0,
        );
        assert_eq!(
            s.current(),
            Some("Event/.tlm/EV20261218-100000-000007.jsonl")
        );
        // No growth for 5 s: ended and closed.
        s.tick(t0 + 2000);
        s.tick(t0 + 7100);
        assert_eq!(s.current(), None);
        assert!(s.tracker().current().is_none());
        s.on_record(&rec(t0 + 8000)); // not written anywhere
        let text =
            fs::read_to_string(sd.join("Event/.tlm/EV20261218-100000-000007.jsonl")).unwrap();
        let t = telemetry::parse(&text);
        let h = t.header.unwrap();
        assert_eq!(
            (h.clip_start_source.as_str(), h.gps.rate_hz),
            ("created", 10.0)
        );
        assert_eq!(
            t.records.len(),
            8 + 10,
            "lead-in from 1 s before the first frame"
        );
        assert_eq!(t.marks.len(), 1);
        assert_eq!(s.errors, 0);
        // Cleanup keeps sidecars with a clip and young orphans.
        fs::create_dir_all(sd.join("Normal/.tlm")).unwrap();
        fs::write(sd.join("Normal/.tlm/NO20261218-090000-000001.jsonl"), b"{}").unwrap();
        assert_eq!(s.cleanup(), 0);
        let _ = fs::remove_dir_all(&sd);
    }
}
