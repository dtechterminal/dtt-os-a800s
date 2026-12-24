//! The files the app downloads: `index.json` and one `<CC>.json` per country.
//!
//! A country file is written again only when its cameras changed, so its checksum in
//! the index holds and phones do not fetch it for nothing. A country whose answer is missing, or suddenly has far fewer
//! cameras (a mapping accident, a half answer), keeps its last file.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::cameras::{Record, records};
use crate::osm;

pub const INDEX: &str = "index.json";
const INDEX_FORMAT: &str = "dtt-speedcam-index";
const FILE_FORMAT: &str = "dtt-speedcam-country";
const LICENCE: &str = "ODbL 1.0";
const ATTRIBUTION: &str = "© OpenStreetMap contributors";
/// A list of at least this many…
const CHECK_FROM: usize = 20;
/// … does not shrink to less than this share of itself in one run.
const LEAST_SHARE: f64 = 0.6;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// ISO 3166-1 alpha-2.
    pub code: String,
    pub cameras: usize,
    /// The day of the data in the file.
    pub updated: String,
    pub bytes: usize,
    pub sha256: String,
    /// The middle of the country's cameras (medians): which countries are near each other.
    pub center: (f64, f64),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Index {
    format: String,
    v: u32,
    licence: String,
    attribution: String,
    /// The newest data asked for, changed or not.
    pub checked: String,
    pub countries: Vec<Entry>,
}

#[derive(Serialize)]
struct Header<'a> {
    format: &'a str,
    v: u32,
    country: &'a str,
    updated: &'a str,
    licence: &'a str,
    attribution: &'a str,
}

/// One record a line, so a change of the list is a change of its lines.
fn country_file(code: &str, date: &str, records: &[Record]) -> Vec<u8> {
    let header = Header {
        format: FILE_FORMAT,
        v: 1,
        country: code,
        updated: date,
        licence: LICENCE,
        attribution: ATTRIBUTION,
    };
    let mut s = serde_json::to_string(&header).expect("serialises");
    s.pop();
    s += ",\"records\":[\n";
    let lines: Vec<String> = records
        .iter()
        .map(|r| serde_json::to_string(r).expect("serialises"))
        .collect();
    s += &lines.join(",\n");
    s += "\n]}\n";
    s.into_bytes()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    (v[v.len() / 2] * 100.0).round() / 100.0
}

/// The records part of a file (what is compared with the last one).
fn body(file: &[u8]) -> &[u8] {
    let at = file.windows(11).position(|w| w == b"\"records\":[");
    &file[at.unwrap_or(0)..]
}

/// The index of the last lists; `None` before the first run.
pub fn index(previous: Option<&Path>) -> Result<Option<Index>, String> {
    let Some(p) = previous.map(|p| p.join(INDEX)).filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let b = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let index = serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(Some(index))
}

/// Builds `out` from the answers in `raw` (`<CC>.json`) and the last lists in `previous`.
/// Returns a line per country worth telling about.
pub fn build(raw: &Path, previous: Option<&Path>, out: &Path) -> Result<Vec<String>, String> {
    let io = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    std::fs::create_dir_all(out).map_err(|e| io(out, e))?;
    let old = index(previous)?;
    let mut checked = old.as_ref().map_or(String::new(), |o| o.checked.clone());
    let mut files: BTreeMap<String, (Entry, Vec<u8>)> = BTreeMap::new();
    for e in old.map(|o| o.countries).unwrap_or_default() {
        // A country taken off the list loses its old file too.
        if !crate::COUNTRIES.split_whitespace().any(|c| c == e.code) {
            continue;
        }
        let p = previous
            .expect("has an index")
            .join(format!("{}.json", e.code));
        let b = std::fs::read(&p).map_err(|e| io(&p, e))?;
        files.insert(e.code.clone(), (e, b));
    }
    let mut log = Vec::new();
    for code in crate::COUNTRIES.split_whitespace() {
        let p = raw.join(format!("{code}.json"));
        if !p.is_file() {
            if files.contains_key(code) {
                log.push(format!("{code}: no answer, last list kept"));
            }
            continue;
        }
        let data = match osm::read(&std::fs::read(&p).map_err(|e| io(&p, e))?) {
            Ok(d) => d,
            Err(e) => {
                log.push(format!("{code}: {e}"));
                continue;
            }
        };
        if data.date > checked {
            checked.clone_from(&data.date);
        }
        let cams = records(&data);
        let last = files.get(code).map_or(0, |f| f.0.cameras);
        if last >= CHECK_FROM && (cams.len() as f64) < last as f64 * LEAST_SHARE {
            log.push(format!(
                "{code}: {} cameras after {last}: not believed, last list kept",
                cams.len()
            ));
            continue;
        }
        if cams.is_empty() {
            files.remove(code);
            continue;
        }
        let file = country_file(code, &data.date, &cams);
        if files.get(code).is_some_and(|f| body(&f.1) == body(&file)) {
            continue;
        }
        let with = |f: fn(&Record) -> bool| cams.iter().filter(|c| f(c)).count();
        log.push(format!(
            "{code}: {} cameras (was {last}): {} with a limit, {} one direction, {} a two-way road, {} no direction",
            cams.len(),
            with(|c| c.speed_limit_kmh.is_some()),
            with(|c| !c.bidirectional),
            with(|c| c.bidirectional && c.bearing.is_some()),
            with(|c| c.bearing.is_none()),
        ));
        let entry = Entry {
            code: code.into(),
            cameras: cams.len(),
            updated: data.date,
            bytes: file.len(),
            sha256: hex(&file),
            center: (
                median(cams.iter().map(|c| c.lat).collect()),
                median(cams.iter().map(|c| c.lon).collect()),
            ),
        };
        files.insert(code.into(), (entry, file));
    }
    if files.is_empty() {
        return Err("no country has a list".into());
    }
    let mut countries = Vec::new();
    for (code, (entry, file)) in files {
        let p = out.join(format!("{code}.json"));
        std::fs::write(&p, file).map_err(|e| io(&p, e))?;
        countries.push(entry);
    }
    let index = Index {
        format: INDEX_FORMAT.into(),
        v: 1,
        licence: LICENCE.into(),
        attribution: ATTRIBUTION.into(),
        checked,
        countries,
    };
    let p = out.join(INDEX);
    let mut b = serde_json::to_vec(&index).expect("serialises");
    b.push(b'\n');
    std::fs::write(&p, b).map_err(|e| io(&p, e))?;
    let p = out.join("README.md");
    std::fs::write(&p, README).map_err(|e| io(&p, e))?;
    Ok(log)
}

const README: &str = "# Speed cameras by country

Made from OpenStreetMap by `tools/speedcamgen` for the DTT Dashcam app, which downloads the files \
of the countries its owner picks.

Data © OpenStreetMap contributors, available under the Open Database Licence (ODbL) 1.0: \
<https://www.openstreetmap.org/copyright>. These files are a derived database under the same licence.

A camera is missing or wrong? Correct it on <https://www.openstreetmap.org>; the next run picks it up.
";

fn hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
