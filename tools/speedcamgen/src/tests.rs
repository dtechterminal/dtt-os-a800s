//! `tests/fixtures/LU.json` is made by hand in the form of an answer: invented cameras on
//! invented straight roads.

use std::path::{Path, PathBuf};

use crate::cameras::{Kind, Record, records};
use crate::lists::{self, Index};
use crate::osm;

const ANSWER: &str = include_str!("../tests/fixtures/LU.json");

fn list() -> Vec<Record> {
    records(&osm::read(ANSWER.as_bytes()).unwrap())
}

/// (kind, limit, course, both ways)
fn seen(id: &str) -> (Kind, Option<u8>, Option<f64>, bool) {
    let l = list();
    let r = l
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("no {id}"));
    (r.kind, r.speed_limit_kmh, r.bearing, r.bidirectional)
}

#[test]
fn a_relation_gives_the_course_and_the_limit() {
    use Kind::*;
    assert_eq!(seen("n1"), (SpeedFixed, Some(70), Some(0.0), false));
    // One relation each way: one camera for both, with the road's limit.
    assert_eq!(seen("n2"), (SpeedFixed, Some(90), Some(0.0), true));
    // Section control without devices: a camera at its end and one at its start.
    assert_eq!(seen("r4"), (SpeedAverage, Some(90), Some(90.0), false));
    assert_eq!(
        seen("r4-start"),
        (SpeedAverage, Some(90), Some(90.0), false)
    );
}

#[test]
fn a_direction_tag_is_where_the_lens_looks_or_the_way_along_the_road() {
    use Kind::*;
    // Looks north, at the traffic going south.
    assert_eq!(seen("n3"), (SpeedFixed, Some(90), Some(180.0), false));
    assert_eq!(seen("n7"), (SpeedFixed, Some(90), Some(180.0), false));
    // The limit of the direction it watches.
    assert_eq!(seen("n9"), (SpeedFixed, Some(70), Some(270.0), false));
}

#[test]
fn the_road_gives_the_rest() {
    use Kind::*;
    // One-way carriageways, whatever the lens does.
    assert_eq!(seen("n4"), (SpeedFixed, Some(130), Some(90.0), false));
    assert_eq!(seen("n5"), (SpeedFixed, Some(110), Some(270.0), false));
    // At a crossing it may be either road's; away from roads, nobody's.
    assert_eq!(seen("n6"), (RedLight, None, None, true));
    assert_eq!(seen("n10"), (SpeedFixed, Some(50), None, true));
    let ids: Vec<String> = list().into_iter().map(|r| r.id).collect();
    assert!(!ids.contains(&"n8".into()), "a disused camera");
    assert_eq!(ids.len(), 11, "{ids:?}");
}

#[test]
fn half_an_answer_is_no_answer() {
    let remark = ANSWER.replacen(
        "\"elements\"",
        "\"remark\":\"runtime error: Query timed out\",\"elements\"",
        1,
    );
    assert!(
        osm::read(remark.as_bytes())
            .unwrap_err()
            .contains("timed out")
    );
    assert!(osm::read(ANSWER.replace("\"area\"", "\"count\"").as_bytes()).is_err());
    assert!(osm::read(&ANSWER.as_bytes()[..900]).is_err());
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("speedcamgen-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn sub(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = self.0.join(name);
        std::fs::create_dir_all(&d).unwrap();
        for (f, text) in files {
            std::fs::write(d.join(f), text).unwrap();
        }
        d
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn index(d: &Path) -> Index {
    serde_json::from_slice(&std::fs::read(d.join(lists::INDEX)).unwrap()).unwrap()
}

/// `n` cameras in a field.
fn answer(date: &str, n: usize) -> String {
    let nodes: Vec<String> = (0..n)
        .map(|i| {
            let lat = 58.0 + i as f64 / 100.0;
            format!(
                r#"{{"type":"node","id":{i},"lat":{lat},"lon":25.0,"tags":{{"highway":"speed_camera"}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"osm3s":{{"timestamp_osm_base":"{date}T00:00:00Z"}},"elements":[{{"type":"area","id":1}},{}]}}"#,
        nodes.join(",")
    )
}

#[test]
fn a_list_changes_only_with_its_cameras() {
    let d = Dir::new("same");
    let one = d.sub(
        "raw1",
        &[("EE.json", &answer("2026-12-01", 30)), ("LU.json", ANSWER)],
    );
    let first = d.sub("out1", &[]);
    lists::build(&one, None, &first).unwrap();
    let i = index(&first);
    assert_eq!(i.checked, "2026-12-20");
    let codes: Vec<(&str, usize)> = i.countries.iter().map(|c| (&*c.code, c.cameras)).collect();
    assert_eq!(codes, [("EE", 30), ("LU", 11)]);
    assert_eq!(i.countries[0].center, (58.15, 25.0));

    // A week later: the same cameras in Estonia, no answer for Luxembourg.
    let two = d.sub("raw2", &[("EE.json", &answer("2026-12-27", 30))]);
    let second = d.sub("out2", &[]);
    let log = lists::build(&two, Some(&first), &second).unwrap();
    assert_eq!(log, ["LU: no answer, last list kept"]);
    let j = index(&second);
    assert_eq!(j.checked, "2026-12-27");
    assert_eq!(j.countries, i.countries);
    for f in ["EE.json", "LU.json"] {
        let read = |d: &Path| std::fs::read(d.join(f)).unwrap();
        assert_eq!(read(&first), read(&second), "{f}");
    }
}

#[test]
fn a_country_that_bans_warnings_has_no_list() {
    let (all, banned) = (crate::COUNTRIES, crate::BANNED);
    let banned: Vec<&str> = banned.split_whitespace().collect();
    assert!(all.split_whitespace().all(|c| !banned.contains(&c)));

    // Nor does it keep the one it had, and a new answer changes nothing.
    let d = Dir::new("banned");
    let (first, second) = (d.sub("out1", &[]), d.sub("out2", &[]));
    let raw = d.sub("raw1", &[("EE.json", &answer("2026-12-01", 30))]);
    lists::build(&raw, None, &first).unwrap();
    let text = std::fs::read_to_string(first.join(lists::INDEX)).unwrap();
    std::fs::write(first.join(lists::INDEX), text.replace("\"EE\"", "\"DE\"")).unwrap();
    std::fs::rename(first.join("EE.json"), first.join("DE.json")).unwrap();
    let raw = d.sub(
        "raw2",
        &[("DE.json", &answer("2026-12-02", 30)), ("LU.json", ANSWER)],
    );
    lists::build(&raw, Some(&first), &second).unwrap();
    let codes: Vec<String> = index(&second)
        .countries
        .into_iter()
        .map(|c| c.code)
        .collect();
    assert_eq!(codes, ["LU"]);
    assert!(!second.join("DE.json").exists());
}

#[test]
fn a_list_that_loses_half_its_cameras_is_not_believed() {
    let d = Dir::new("shrink");
    let first = d.sub("out1", &[]);
    let raw = d.sub("raw1", &[("EE.json", &answer("2026-12-01", 30))]);
    lists::build(&raw, None, &first).unwrap();
    for (n, kept) in [(15, 30), (20, 20)] {
        let raw = d.sub(&format!("raw{n}"), &[("EE.json", &answer("2026-12-27", n))]);
        let out = d.sub(&format!("out{n}"), &[]);
        lists::build(&raw, Some(&first), &out).unwrap();
        assert_eq!(index(&out).countries[0].cameras, kept);
    }
    let empty = d.sub("raw0", &[]);
    assert!(lists::build(&empty, None, &d.sub("out0", &[])).is_err());
}

#[test]
fn a_busy_server_does_not_keep_the_other_countries_waiting() {
    let codes = ["AD", "AE", "EE"].map(String::from);
    let servers = ["one", "two"].map(String::from);
    let mut asked = Vec::new();
    let mut waits = Vec::new();
    // AD never answers, AE at its second try.
    let any = crate::ask_all(
        &codes,
        &servers,
        |server, code| {
            asked.push(format!("{code} {server}"));
            let n = asked.iter().filter(|a| a.starts_with(code)).count();
            let ok = code == "EE" || (code == "AE" && n == 2);
            ok.then_some(()).ok_or("busy".into())
        },
        |ok| waits.push(ok),
    );
    assert!(any);
    assert_eq!(
        asked,
        [
            "AD one", "AE two", "EE one", "AD one", "AE two", "AD two", "AD one"
        ]
    );
    // Nothing to wait for after the last.
    assert_eq!(waits, [false, false, true, false, true, false]);
    // Servers that are down are left alone.
    let mut n = 0;
    let many = vec!["AD".to_string(); 50];
    assert!(!crate::ask_all(
        &many,
        &servers,
        |_, _| {
            n += 1;
            Err("down".into())
        },
        |_| ()
    ));
    assert_eq!(n, crate::GIVE_UP);
}
