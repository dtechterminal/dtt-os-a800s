//! Saved results on the SD card: `<sd>/DTT/Performance/<id>.json` (summary, laps, line) and
//! `<id>.rows.csv` (the fixes). Never inside the recorder's folders. Files are written to a
//! temporary name and renamed, so a power cut leaves the old version or the new one.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use dtt_core::performance::{ResultDetail, ResultSummary, ResultsPage, is_result_id, kind};
use serde::{Deserialize, Serialize};

use crate::engine::Row;

/// Folder of results under the SD root.
pub const DIR: &str = "DTT/Performance";
/// Results per page at most.
pub const MAX_PAGE: usize = 200;

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    detail: ResultDetail,
    /// GPS time of `started_at` in seconds (exact, for the trace).
    t0: f64,
}

/// The results folder.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The store under the SD root `sd`.
    pub fn new(sd: &Path) -> Store {
        Store { dir: sd.join(DIR) }
    }

    /// The folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A new id `YYYYMMDD-HHMMSS-<a|d|l>[-n]` from the GPS start time (UTC).
    pub fn new_id(&self, result_kind: &str, t0: f64) -> String {
        let s = dtt_core::time::format_rfc3339(t0.floor() as i64);
        let k = match result_kind {
            kind::DECEL => 'd',
            kind::LAP => 'l',
            _ => 'a',
        };
        let base = format!(
            "{}{}{}-{}{}{}-{k}",
            &s[0..4],
            &s[5..7],
            &s[8..10],
            &s[11..13],
            &s[14..16],
            &s[17..19]
        );
        if !self.json(&base).exists() {
            return base;
        }
        (2..)
            .map(|n| format!("{base}-{n}"))
            .find(|id| !self.json(id).exists())
            .expect("free id")
    }

    fn json(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn rows(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.rows.csv"))
    }

    /// Writes a result (its `summary.id` must be set).
    pub fn save(&self, detail: &ResultDetail, t0: f64, rows: &[Row]) -> io::Result<()> {
        let id = &detail.summary.id;
        if !is_result_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad result id"));
        }
        fs::create_dir_all(&self.dir)?;
        let mut d = detail.clone();
        d.trace.clear();
        let json = serde_json::to_vec(&Stored { detail: d, t0 }).map_err(io::Error::other)?;
        atomic_write(&self.rows(id), write_rows(rows).as_bytes())?;
        atomic_write(&self.json(id), &json)
    }

    fn stored(&self, id: &str) -> io::Result<Stored> {
        if !is_result_id(id) {
            return Err(io::ErrorKind::NotFound.into());
        }
        serde_json::from_slice(&fs::read(self.json(id))?).map_err(io::Error::other)
    }

    /// One result with its fixes.
    pub fn load(&self, id: &str) -> io::Result<(ResultDetail, f64, Vec<Row>)> {
        let s = self.stored(id)?;
        let rows = fs::read_to_string(self.rows(id))
            .map(|t| read_rows(&t))
            .unwrap_or_default();
        Ok((s.detail, s.t0, rows))
    }

    /// The summary of one result. The fixes stay on the card: a list of long lap sessions is
    /// megabytes of them.
    pub fn summary(&self, id: &str) -> io::Result<ResultSummary> {
        self.stored(id).map(|s| s.detail.summary)
    }

    /// Newest first; `cursor` is the last id of the previous page.
    pub fn list(&self, limit: usize, cursor: Option<&str>) -> ResultsPage {
        let mut ids: Vec<String> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().into_string().ok()?;
                let id = n.strip_suffix(".json")?;
                is_result_id(id).then(|| id.to_string())
            })
            .collect();
        ids.sort_by(|a, b| b.cmp(a));
        let limit = limit.clamp(1, MAX_PAGE);
        let start = cursor.map_or(0, |c| {
            ids.iter().position(|i| i.as_str() < c).unwrap_or(ids.len())
        });
        let mut items = Vec::new();
        let mut i = start;
        while i < ids.len() && items.len() < limit {
            if let Ok(s) = self.summary(&ids[i]) {
                items.push(s);
            }
            i += 1;
        }
        let next_cursor = (i < ids.len())
            .then(|| items.last().map(|s| s.id.clone()))
            .flatten();
        ResultsPage { items, next_cursor }
    }

    /// The newest result id.
    pub fn newest(&self) -> Option<String> {
        self.list(1, None).items.into_iter().next().map(|s| s.id)
    }

    /// Deletes a result; false when there was none.
    pub fn delete(&self, id: &str) -> io::Result<bool> {
        if !is_result_id(id) || !self.json(id).exists() {
            return Ok(false);
        }
        fs::remove_file(self.json(id))?;
        let _ = fs::remove_file(self.rows(id));
        Ok(true)
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_data()?;
    }
    fs::rename(&tmp, path)
}

const ROWS_HEADER: &str = "t,valid,lat,lon,speed_mps,heading_deg,alt_m,sats,hdop,g_long";

fn opt(v: Option<f64>, dp: usize) -> String {
    v.filter(|x| x.is_finite())
        .map_or(String::new(), |x| format!("{x:.dp$}"))
}

/// The rows file text.
pub fn write_rows(rows: &[Row]) -> String {
    let mut s = String::with_capacity(rows.len() * 80 + 64);
    s.push_str(ROWS_HEADER);
    s.push('\n');
    for r in rows {
        s.push_str(&format!(
            "{:.3},{},{},{},{:.3},{},{},{},{},{}\n",
            r.t,
            u8::from(r.valid),
            opt(r.lat, 8),
            opt(r.lon, 8),
            r.speed_mps,
            opt(r.heading_deg, 2),
            opt(r.alt_m, 1),
            r.sats.map_or(String::new(), |n| n.to_string()),
            opt(r.hdop, 1),
            opt(r.g_long, 3),
        ));
    }
    s
}

/// Parses a rows file (skips bad lines).
pub fn read_rows(text: &str) -> Vec<Row> {
    let f = |s: &str| s.parse::<f64>().ok();
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let c: Vec<&str> = l.split(',').collect();
            if c.len() < 10 {
                return None;
            }
            Some(Row {
                t: f(c[0])?,
                valid: c[1] == "1",
                lat: f(c[2]),
                lon: f(c[3]),
                speed_mps: f(c[4])?,
                heading_deg: f(c[5]),
                alt_m: f(c[6]),
                sats: c[7].parse().ok(),
                hdop: f(c[8]),
                g_long: f(c[9]),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("perf-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn detail(id: &str) -> ResultDetail {
        ResultDetail {
            summary: ResultSummary {
                id: id.into(),
                kind: "accel".into(),
                started_at: "2026-12-18T09:00:00.000Z".into(),
                quality: "good".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn ids_save_list_delete() {
        let sd = tmp("a");
        let st = Store::new(&sd);
        let t0 = 1_797_584_400.5;
        let id = st.new_id("accel", t0);
        assert_eq!(id, "20261218-090000-a");
        let rows = vec![
            Row {
                t: t0,
                valid: true,
                lat: Some(52.5),
                lon: Some(13.4),
                speed_mps: 1.5,
                sats: Some(9),
                ..Default::default()
            },
            Row {
                t: t0 + 0.1,
                speed_mps: 2.0,
                ..Default::default()
            },
        ];
        st.save(&detail(&id), t0, &rows).unwrap();
        assert_eq!(st.new_id("accel", t0), "20261218-090000-a-2");
        st.save(&detail("20261218-090000-a-2"), t0, &[]).unwrap();
        st.save(&detail("20261218-100000-d"), t0, &[]).unwrap();
        let p = st.list(2, None);
        let ids: Vec<_> = p.items.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["20261218-100000-d", "20261218-090000-a-2"]);
        let p2 = st.list(2, p.next_cursor.as_deref());
        assert_eq!(p2.items.len(), 1);
        assert_eq!(p2.next_cursor, None);
        let (d, t, r) = st.load(&id).unwrap();
        assert_eq!((d.summary.id.as_str(), t), (id.as_str(), t0));
        assert_eq!(r, rows);
        assert!(st.delete(&id).unwrap());
        assert!(!st.delete(&id).unwrap());
        assert!(st.load("../etc").is_err());
        assert!(st.summary("../etc").is_err());
        let _ = fs::remove_dir_all(&sd);
    }

    /// The rows files are not even opened for a list: here each is a FIFO nobody writes, and
    /// opening one would wait for ever.
    #[test]
    fn a_list_reads_no_rows() {
        let sd = tmp("fifo");
        let st = Store::new(&sd);
        let id = "20261218-090000-l";
        st.save(&detail(id), 1.0, &[]).unwrap();
        fs::remove_file(st.rows(id)).unwrap();
        let p = std::ffi::CString::new(st.rows(id).into_os_string().into_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path, alive for the call.
        assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send((st.list(50, None).items.len(), st.newest())));
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(got, Ok((1, Some(id.to_string()))));
        let _ = fs::remove_dir_all(&sd);
    }
}
