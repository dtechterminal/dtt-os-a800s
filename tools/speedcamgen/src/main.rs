//! speedcamgen: the per-country speed-camera lists the app downloads (tools/speedcamgen/README.md).
//!
//! ```text
//! speedcamgen query CC                      print the Overpass query for a country
//! speedcamgen fetch --raw DIR [--endpoint URL] [--pause S] [CC…]   ask for each country (all)
//! speedcamgen build --raw DIR --out DIR [--previous DIR]           make the files
//! ```

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

mod cameras;
mod limit;
mod lists;
mod osm;
mod road;

/// ISO 3166-1 alpha-2, without India: the app has a better list for it (netbus.in), and without
/// [`BANNED`].
pub const COUNTRIES: &str = "\
AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT \
BV BW BY BZ CA CC CD CF CG CI CK CL CM CN CO CR CU CV CW CX CY CZ DJ DK DM DO DZ EC EE EG EH ER \
ES ET FI FJ FK FM FO GA GB GD GE GG GH GI GL GM GN GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE \
IL IM IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LK LR LS LT LU LV LY \
MA MC MD ME MF MG MH ML MM MN MO MP MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU \
NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RO RU RW SA SB SC SD SE SG SH SI SJ SK SL SM \
SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TT TV TW TZ UA UG UM US UY UZ VA VC \
VE VG VI VN VU WF WS YE ZA ZM ZW";

/// No list is made for these: their law forbids drivers a device or an app that warns of speed
/// cameras. README.md says where that comes from.
pub const BANNED: &str = "BA CH DE FR GF GP LI MK MQ RE RS TR YT";

/// Servers open to any project (wiki.openstreetmap.org/wiki/Overpass_API, 23 Dec 2026), asked in
/// turn when one is busy. Not overpass-api.de: that one is for people who edit the map.
const ENDPOINTS: [&str; 2] = [
    "https://overpass.private.coffee/api/interpreter",
    "https://maps.vk.com/osm/tools/overpass/api/interpreter",
];
/// Says what this is and nothing about who runs it.
const USER_AGENT: &str = "speedcam-list-generator/1 (weekly static lists from OpenStreetMap)";
/// Waits before asking again for a country the server had no time for.
const RETRY_S: [u64; 3] = [30, 90, 240];
const GIVE_UP: u32 = 4;

/// One country, once: `Ok` only with a complete answer, saved as `<CC>.json`.
fn ask(endpoint: &str, code: &str, raw: &Path) -> Result<(), String> {
    let (part, file) = (
        raw.join(format!("{code}.part")),
        raw.join(format!("{code}.json")),
    );
    let out = Command::new("curl")
        .args(["-sS", "--compressed", "--max-time", "240", "-A", USER_AGENT])
        .args(["-w", "%{http_code}", "-o"])
        .arg(&part)
        .arg("--data-urlencode")
        .arg(format!("data={}", osm::query(code)))
        .arg(endpoint)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    let status = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let res = if status == "200" {
        let b = std::fs::read(&part).map_err(|e| e.to_string())?;
        osm::read(&b).and_then(|_| std::fs::rename(&part, &file).map_err(|e| e.to_string()))
    } else {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(format!("HTTP {status} {why}"))
    };
    let _ = std::fs::remove_file(&part);
    res
}

/// Asks for the countries one after another, never two at a time, with a pause between them.
/// What fails is asked again; what still fails is left out (`build` keeps its last list). After
/// `GIVE_UP` countries failed in a row the server is down: no more is asked of it.
fn fetch(raw: &Path, endpoints: &[String], pause: u64, codes: &[String]) -> Result<(), String> {
    std::fs::create_dir_all(raw).map_err(|e| format!("{}: {e}", raw.display()))?;
    for code in codes {
        let _ = std::fs::remove_file(raw.join(format!("{code}.json")));
    }
    let mut failed = 0;
    let mut endpoints = endpoints.iter().cycle();
    let mut endpoint = endpoints.next().expect("one or more");
    for code in codes {
        let mut waits = RETRY_S.iter();
        loop {
            match (ask(endpoint, code, raw), waits.next()) {
                (Ok(()), _) => {
                    eprintln!("{code}: ok");
                    failed = 0;
                    break;
                }
                (Err(e), Some(s)) => {
                    // The one that answers is asked for the next country too.
                    endpoint = endpoints.next().expect("cycles");
                    eprintln!("{code}: {e}; again in {s} s");
                    std::thread::sleep(Duration::from_secs(*s));
                }
                (Err(e), None) => {
                    eprintln!("{code}: {e}; left out");
                    failed += 1;
                    break;
                }
            }
        }
        if failed == GIVE_UP {
            eprintln!("the server does not answer: stopped");
            break;
        }
        std::thread::sleep(Duration::from_secs(pause));
    }
    let any = codes
        .iter()
        .any(|c| raw.join(format!("{c}.json")).is_file());
    any.then_some(()).ok_or("no country answered".into())
}

const USAGE: &str = "usage: speedcamgen query CC
       speedcamgen fetch --raw DIR [--endpoint URL] [--pause SECONDS] [CC...]
       speedcamgen build --raw DIR --out DIR [--previous DIR]";

fn run(args: &[String]) -> Result<(), String> {
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    let (mut raw, mut out, mut previous) = (None, None, None);
    let (mut endpoints, mut pause) = (Vec::new(), 10);
    let mut codes = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--raw" => raw = Some(PathBuf::from(val()?)),
            "--out" => out = Some(PathBuf::from(val()?)),
            "--previous" => previous = Some(PathBuf::from(val()?)),
            "--endpoint" => endpoints.push(val()?),
            "--pause" => pause = val()?.parse().map_err(|_| "--pause: seconds")?,
            c if COUNTRIES.split_whitespace().any(|x| x == c) => codes.push(c.to_string()),
            c if BANNED.split_whitespace().any(|x| x == c) => {
                return Err(format!("{c}: no list, its law bans camera warnings"));
            }
            _ => return Err(format!("{a}?\n{USAGE}")),
        }
    }
    match (cmd.as_str(), raw, out) {
        ("query", None, None) if codes.len() == 1 => {
            print!("{}", osm::query(&codes[0]));
            Ok(())
        }
        ("fetch", Some(raw), None) => {
            if codes.is_empty() {
                codes = COUNTRIES.split_whitespace().map(String::from).collect();
            }
            if endpoints.is_empty() {
                endpoints = ENDPOINTS.map(String::from).to_vec();
            }
            fetch(&raw, &endpoints, pause, &codes)
        }
        ("build", Some(raw), Some(out)) if codes.is_empty() => {
            for l in lists::build(&raw, previous.as_deref(), &out)? {
                println!("{l}");
            }
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
