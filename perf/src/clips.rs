//! The clips a saved result overlaps, found on the card when the result is read (API.md §17.6,
//! `clips`).
//!
//! perfd fills `clips` at save time only while it writes telemetry sidecars (its clip tracker
//! comes from them). On the camera it runs on demand with `--sidecars off` (services.toml), so
//! its results carry no clips; and the clip lock after a test renames the clip set
//! (`Normal/NO…` → `Event/EV…`), so ids saved before the lock go stale. camweb therefore
//! resolves the clips against the card each time a result is read ([`resolve`]): stored ids
//! that are gone are moved to the clip with the same time and index, and a result without clips
//! gets them from the clip names and lengths on the card.
//!
//! Without sidecars the result's camera-clock start is `local_time` (whole seconds, floored), so
//! these ranges are good to about half a second; clip starts come from the names (whole
//! seconds) and clip ends from the clips' lengths.

use std::path::{Path, PathBuf};

use dtt_core::media::{Camera, ClipName};
use dtt_core::performance::{ClipRange, ResultSummary};
use dtt_core::telemetry::{clip_key, local_ms, parse_local_ms};

use crate::engine::Row;
use crate::sidecar::VIDEO_CATEGORIES;

/// Clips longer than this are not expected (the longest setting is 180 s): only clips that
/// start this long before a result can overlap it.
pub const MAX_CLIP_MS: i64 = 10 * 60 * 1000;
/// The lead-in before a test's start that a result's clips cover (as perfd's own ranges).
pub const LEAD_S: f64 = 2.0;

/// One clip on the card.
#[derive(Debug, Clone, PartialEq)]
pub struct CardClip {
    /// `<Category>/<base>`.
    pub id: String,
    /// Time-and-index key (the base without its type code).
    pub key: String,
    /// Camera local ms of the start, from the name.
    pub start_ms: i64,
    /// Camera local ms of the end, from the clip's length (else the next clip's start; `None`
    /// for the newest clip without a length).
    pub end_ms: Option<i64>,
}

/// The video clips on the card, oldest first. `duration` gives a recording's length in
/// seconds; it is asked only for clips that start between `from_ms - MAX_CLIP_MS` and `to_ms`
/// (camera local ms).
pub fn card_clips(
    sd: &Path,
    from_ms: i64,
    to_ms: i64,
    duration: &dyn Fn(&Path) -> Option<f64>,
) -> Vec<CardClip> {
    // (start, index, id, key, file used for the length)
    let mut found: Vec<(i64, u32, String, String, PathBuf)> = Vec::new();
    for cat in VIDEO_CATEGORIES {
        for cam in [Camera::Front, Camera::Rear] {
            let dir = sd.join(cat.folder()).join(cam.folder());
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(c) = ClipName::parse(&name) else {
                    continue;
                };
                if c.camera != cam || c.media_kind() != "video" {
                    continue;
                }
                let base = c.base();
                let id = format!("{}/{base}", cat.folder());
                // Front first: the rear file of a set adds nothing once the front is known.
                if found.iter().any(|f| f.2 == id) {
                    continue;
                }
                let Some(key) = clip_key(&base) else { continue };
                found.push((
                    local_ms(&c.local_time),
                    c.index,
                    id,
                    key.to_owned(),
                    dir.join(&name),
                ));
            }
        }
    }
    found.sort_by_key(|a| (a.0, a.1));
    let starts: Vec<i64> = found.iter().map(|f| f.0).collect();
    found
        .into_iter()
        .enumerate()
        .map(|(i, (start, _, id, key, file))| {
            let near = start <= to_ms && start >= from_ms - MAX_CLIP_MS;
            let next = starts[i + 1..].iter().copied().find(|s| *s > start);
            let end = near
                .then(|| duration(&file))
                .flatten()
                .filter(|d| d.is_finite() && *d > 0.0)
                .map(|d| start + (d * 1000.0).round() as i64)
                .or(next);
            CardClip {
                id,
                key,
                start_ms: start,
                end_ms: end,
            }
        })
        .collect()
}

/// The pieces of `clips` between camera local ms `from` and `to`; `t0_ms` is the result's start
/// on the same clock. An open clip (no end) runs to `to`.
pub fn ranges(clips: &[CardClip], from: i64, to: i64, t0_ms: i64) -> Vec<ClipRange> {
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
    clips
        .iter()
        .filter_map(|c| {
            let a = from.max(c.start_ms);
            let b = to.min(c.end_ms.unwrap_or(to));
            (b > a).then(|| ClipRange {
                clip_id: c.id.clone(),
                clip_from_s: r3((a - c.start_ms) as f64 / 1000.0),
                clip_to_s: r3((b - c.start_ms) as f64 / 1000.0),
                result_from_s: r3((a - t0_ms) as f64 / 1000.0),
            })
        })
        .collect()
}

/// Brings a result's `clips` up to date with the card (see the module docs). `t0` is the
/// result's GPS start (seconds) and `rows` its fixes (the lead-in included).
pub fn resolve(
    sd: &Path,
    summary: &mut ResultSummary,
    t0: f64,
    rows: &[Row],
    duration: &dyn Fn(&Path) -> Option<f64>,
) {
    // Camera local ms of the start: `local_time` is floored to the second.
    let Some(start_ms) = summary
        .local_time
        .as_deref()
        .and_then(parse_local_ms)
        .map(|ms| ms + 500)
    else {
        return;
    };
    let at = |t: f64| start_ms + ((t - t0) * 1000.0).round() as i64;
    let from = at(rows.first().map_or(t0 - LEAD_S, |r| r.t));
    let to = at(rows
        .last()
        .map_or(t0 + summary.time_s.unwrap_or(0.0), |r| r.t));
    let exists = |id: &str| {
        let Some((cat, base)) = id.split_once('/') else {
            return false;
        };
        [Camera::Front, Camera::Rear].iter().any(|cam| {
            std::fs::read_dir(sd.join(cat).join(cam.folder())).is_ok_and(|rd| {
                rd.flatten().any(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with(base) && n.len() > base.len())
                })
            })
        })
    };
    if !summary.clips.is_empty() {
        if summary.clips.iter().all(|c| exists(&c.clip_id)) {
            return;
        }
        let card = card_clips(sd, from, to, &|_| None);
        for c in &mut summary.clips {
            if exists(&c.clip_id) {
                continue;
            }
            let key = c
                .clip_id
                .split_once('/')
                .and_then(|(_, b)| clip_key(b))
                .map(str::to_owned);
            if let Some(m) = card.iter().find(|m| Some(&m.key) == key.as_ref()) {
                c.clip_id = m.id.clone();
            }
        }
        return;
    }
    let card = card_clips(sd, from, to, duration);
    summary.clips = ranges(&card, from, to, start_ms);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "perf-clips-{tag}-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(sd: &Path, rel: &str) {
        let p = sd.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    fn row(t: f64) -> Row {
        Row {
            t,
            valid: true,
            ..Row::default()
        }
    }

    fn summary(local: &str, time_s: f64) -> ResultSummary {
        ResultSummary {
            id: "20261220-101030-a".into(),
            kind: "accel".into(),
            started_at: "2026-12-20T04:40:30.300Z".into(),
            local_time: Some(local.into()),
            time_s: Some(time_s),
            quality: "good".into(),
            ..ResultSummary::default()
        }
    }

    /// recorderd's layout: front, front low-res and rear per set, 60 s sets; the set the test
    /// ran in was locked (EV). Clip lengths 60 s from the duration function.
    #[test]
    fn a_result_without_clips_gets_them_from_the_card() {
        let sd = tmp("fill");
        for base in [
            "Normal/{c}/NO20261220-100900-000011",
            "Event/{c}/EV20261220-101000-000012",
            "Normal/{c}/NO20261220-101100-000013",
        ] {
            for (cam, l) in [("Front", 'F'), ("Back", 'B'), (".s_Front", 'F')] {
                touch(&sd, &format!("{}{l}.mp4", base.replace("{c}", cam)));
            }
        }
        // A test from 10:10:30 (camera clock) lasting 6.2 s, with the 2 s lead-in.
        let mut s = summary("2026-12-20T10:10:30", 6.2);
        let t0 = 1_797_741_630.3;
        let rows: Vec<Row> = (0..=82)
            .map(|i| row(t0 - 2.0 + f64::from(i) * 0.1))
            .collect();
        let asked = std::cell::Cell::new(0);
        resolve(&sd, &mut s, t0, &rows, &|p| {
            asked.set(asked.get() + 1);
            assert!(p.to_string_lossy().ends_with("F.mp4"), "{}", p.display());
            Some(60.0)
        });
        assert_eq!(s.clips.len(), 1, "{:?}", s.clips);
        let c = &s.clips[0];
        assert_eq!(c.clip_id, "Event/EV20261220-101000-000012");
        assert!((c.clip_from_s - 28.5).abs() < 0.01, "{c:?}");
        assert!((c.clip_to_s - 36.7).abs() < 0.01, "{c:?}");
        assert!((c.result_from_s + 2.0).abs() < 0.01, "{c:?}");
        // Only clips near the result are opened for their length.
        assert!(asked.get() <= 3, "{}", asked.get());
        std::fs::remove_dir_all(&sd).unwrap();
    }

    /// A run across a clip boundary lists both clips, in order; the newest clip has no length
    /// yet (still recording) and runs to the result's end.
    #[test]
    fn a_run_across_a_boundary_lists_both_clips() {
        let sd = tmp("span");
        touch(&sd, "Normal/Front/NO20261220-101000-000012F.mp4");
        touch(&sd, "Normal/Front/NO20261220-101100-000013F.mp4");
        let mut s = summary("2026-12-20T10:10:57", 8.0);
        let t0 = 1000.0;
        let rows: Vec<Row> = (0..=100)
            .map(|i| row(t0 - 2.0 + f64::from(i) * 0.1))
            .collect();
        resolve(&sd, &mut s, t0, &rows, &|p| {
            p.to_string_lossy().contains("000012").then_some(60.0)
        });
        let ids: Vec<&str> = s.clips.iter().map(|c| c.clip_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Normal/NO20261220-101000-000012",
                "Normal/NO20261220-101100-000013"
            ]
        );
        assert!((s.clips[0].clip_to_s - 60.0).abs() < 0.01);
        assert!((s.clips[1].clip_from_s).abs() < 0.01);
        assert!(
            (s.clips[1].result_from_s - 2.5).abs() < 0.01,
            "{:?}",
            s.clips[1]
        );
        std::fs::remove_dir_all(&sd).unwrap();
    }

    /// Stored clips (perfd with sidecars) that the lock renamed follow the clip; ones still on
    /// the card stay as they are.
    #[test]
    fn stored_clips_follow_a_lock() {
        let sd = tmp("moved");
        touch(&sd, "Event/Front/EV20261220-101000-000012F.mp4");
        let mut s = summary("2026-12-20T10:10:30", 6.2);
        s.clips = vec![ClipRange {
            clip_id: "Normal/NO20261220-101000-000012".into(),
            clip_from_s: 28.0,
            clip_to_s: 36.0,
            result_from_s: -2.0,
        }];
        resolve(&sd, &mut s, 1000.0, &[], &|_| panic!("no lengths needed"));
        assert_eq!(s.clips[0].clip_id, "Event/EV20261220-101000-000012");
        assert_eq!(s.clips[0].clip_from_s, 28.0);
        resolve(&sd, &mut s, 1000.0, &[], &|_| panic!("no lengths needed"));
        assert_eq!(s.clips[0].clip_id, "Event/EV20261220-101000-000012");
        std::fs::remove_dir_all(&sd).unwrap();
    }

    /// Without a camera-clock start nothing can be matched; nothing is made up.
    #[test]
    fn no_local_time_no_clips() {
        let sd = tmp("none");
        touch(&sd, "Normal/Front/NO20261220-101000-000012F.mp4");
        let mut s = summary("2026-12-20T10:10:30", 6.2);
        s.local_time = None;
        resolve(&sd, &mut s, 1000.0, &[], &|_| Some(60.0));
        assert!(s.clips.is_empty());
        std::fs::remove_dir_all(&sd).unwrap();
    }
}
