//! The camera clock (docs/CONTRACTS.md "Camera clock"): the system clock holds UTC in every
//! boot type; the zone camweb keeps in the zone file names the clips and stamps the burn-in;
//! GPS sets a clock that was never set and steps one that is off by more than 2 s.
//!
//! History: A49 (clips named an offset ahead when the clock held local time) and the car test of
//! 20 Dec 2026 (the screen showed UTC after every boot until a phone connected; GPS never set
//! the clock).

mod common;

use std::time::{SystemTime, UNIX_EPOCH};

use common::tempdir;
use recorderd::engine::{Command, Input};
use recorderd::hal::Clock;
use recorderd::hal::sim::SystemClock;
use recorderd::runner::{SimOptions, queue, run_merged};
use serde_json::json;

const IST: i64 = 19_800;
/// The simulation's start: 2026-12-18T09:00:00Z.
const T0: i64 = 1_797_584_400;

fn time(offset: i64) -> Command {
    serde_json::from_value(json!({"op": "time", "utc_offset_s": offset, "source": "phone"}))
        .unwrap()
}

fn rmc(utc: i64) -> String {
    rmc_on(utc, "181226")
}

fn rmc_on(utc: i64, date: &str) -> String {
    let s = utc.rem_euclid(86_400);
    let body = format!(
        "GNRMC,{:02}{:02}{:02}.00,A,5231.2000,N,01324.3000,E,0.0,0.0,{date},,,A,V",
        s / 3600,
        s / 60 % 60,
        s % 60
    );
    perf::nmea::sentence(&body)
}

fn clip_names(sd: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![sd.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "mp4") {
                out.push(p.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn the_zone_file_names_the_clips_from_the_start() {
    let dir = tempdir("clock-zone");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let zone = dir.join("utc_offset_s");
    // recorderd kept UTC+1 from an earlier boot; the phone set India in a cardv boot since.
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("recorderd-state.json"),
        r#"{"utc_offset_s":3600,"time_source":"phone","next_moment":1}"#,
    )
    .unwrap();
    dtt_core::clock::write_offset(&zone, IST).unwrap();
    let env = recorderd::simulation::build(&common::spec(2), &sd, &data).unwrap();
    let mut engine = env.engine;
    engine.set_zone_file(zone.clone());
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    engine.shutdown();
    // 09:00 UTC is 14:30 in India; the clock itself was never moved.
    let names = clip_names(&sd);
    assert!(!names.is_empty());
    assert!(
        names.iter().all(|n| n.starts_with("NO20261218-1430")),
        "{names:?}"
    );
    assert_eq!(env.clock.steps(), 0);
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("recorderd-state.json")).unwrap()).unwrap();
    assert_eq!(state["utc_offset_s"], IST);
    assert!(state.get("clock_local_boot").is_none());

    // A missing or broken zone file keeps what recorderd kept.
    std::fs::write(&zone, "not a number\n").unwrap();
    let dir2 = tempdir("clock-zone-2");
    let env = recorderd::simulation::build(&common::spec(2), &dir2.join("sd"), &data).unwrap();
    let mut engine = env.engine;
    engine.set_zone_file(zone);
    engine.set_zone_file(dir.join("missing"));
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    engine.shutdown();
    let names = clip_names(&dir2.join("sd"));
    assert!(
        names.iter().all(|n| n.starts_with("NO20261218-1430")),
        "{names:?}"
    );
}

#[test]
fn the_time_op_changes_the_zone_and_never_the_clock() {
    let dir = tempdir("clock-op");
    let mut env =
        recorderd::simulation::build(&common::spec(2), &dir.join("sd"), &dir.join("data")).unwrap();
    let before = env.clock.utc_us_at(0);
    let r = env.engine.command(time(IST));
    assert_eq!(r["ok"], json!(true), "{r}");
    let r = env.engine.command(time(-3600));
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(env.clock.utc_us_at(0), before);
    assert_eq!(env.clock.steps(), 0);
    let r = env.engine.command(time(15 * 3600));
    assert_eq!(r["error"]["code"], "invalid_value", "{r}");
}

#[test]
fn gps_steps_a_wrong_clock_after_two_agreeing_fixes() {
    let dir = tempdir("clock-gps");
    let mut env =
        recorderd::simulation::build(&common::spec(2), &dir.join("sd"), &dir.join("data")).unwrap();
    let events = env.engine.bus.subscribe();
    let c = env.engine.command(Command::Clock);
    assert_eq!(c["gps_sets"], 0, "{c}");
    assert_eq!(c["gps_agrees"], false, "{c}");
    let s = 1_000_000u64;
    // The clock (09:00:00Z at mono 0) is 5 h 30 min ahead of GPS: it held local time.
    let gps0 = T0 - IST;
    // A receiver that has the year wrong neither steps the clock nor agrees with it.
    env.engine.handle(Input::Gps(s / 2, rmc_on(T0, "181206")));
    assert_eq!(env.engine.command(Command::Clock)["gps_agrees"], false);
    // Within the margin: never stepped.
    env.engine.handle(Input::Gps(s, rmc(T0 + 1 - 2)));
    env.engine.handle(Input::Gps(2 * s, rmc(T0 + 2 + 2)));
    assert_eq!(env.clock.steps(), 0);
    // That GPS found the clock right is said, and is no set.
    let c = env.engine.command(Command::Clock);
    assert_eq!(c["gps_agrees"], true, "{c}");
    assert_eq!(c["gps_sets"], 0, "{c}");
    assert_eq!(c["camera_source"], "gps", "{c}");
    // One wrong fix is not enough; a single bad sentence never moves a set clock.
    env.engine.handle(Input::Gps(3 * s, rmc(gps0 + 3)));
    assert_eq!(env.clock.steps(), 0);
    env.engine.handle(Input::Gps(4 * s, rmc(T0 + 4)));
    env.engine.handle(Input::Gps(5 * s, rmc(gps0 + 5)));
    assert_eq!(
        env.clock.steps(),
        0,
        "the fixes in between agreed with the clock"
    );
    // Two in a row that agree: stepped to GPS time.
    env.engine.handle(Input::Gps(6 * s, rmc(gps0 + 6)));
    assert_eq!(env.clock.steps(), 1);
    assert_eq!(env.clock.utc_us_at(6 * s), (gps0 + 6) * 1_000_000);
    // From now on the fixes agree: no more steps.
    for i in 7..12 {
        env.engine.handle(Input::Gps(i * s, rmc(gps0 + i as i64)));
    }
    assert_eq!(env.clock.steps(), 1);
    let clock_pushes = events
        .try_iter()
        .filter(|p| matches!(p, recorderd::engine::Push::Clock { .. }))
        .count();
    assert_eq!(clock_pushes, 1);
    let c = env.engine.command(Command::Clock);
    assert_eq!(c["gps_sets"], 1, "{c}");
    assert_eq!(c["camera_source"], "gps", "{c}");
}

#[test]
fn gps_sets_a_clock_that_was_never_set_at_the_first_fix() {
    let dir = tempdir("clock-unset");
    let mut spec = common::spec(2);
    spec.clock_valid = false;
    spec.start_utc_s = 946_684_800; // 2000-01-01: the RTC lost its time
    let mut env = recorderd::simulation::build(&spec, &dir.join("sd"), &dir.join("data")).unwrap();
    assert!(!env.clock.valid());
    env.engine.handle(Input::Gps(3_000_000, rmc(T0)));
    assert_eq!(env.clock.steps(), 1);
    assert!(env.clock.valid());
    assert_eq!(env.clock.utc_us_at(3_000_000), T0 * 1_000_000);
}

#[test]
fn the_system_clock_is_utc() {
    let clock = SystemClock::default();
    let sys = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as i64
    };
    assert!((clock.utc_us_at(clock.mono_us()) - sys()).abs() < 2_000_000);
    // An earlier instant on the monotonic clock is that much earlier in UTC.
    let now = clock.mono_us();
    let back = now.min(1_000_000);
    let d = clock.utc_us_at(now) - clock.utc_us_at(now - back);
    assert!((d - back as i64).abs() < 100_000, "{d} vs {back}");
    // Without an RTC (bench runs) it never steps the clock.
    assert!(!clock.set_utc_us(clock.mono_us(), sys()));
}

/// A clean stop saves the time in the RTC, and says so when it cannot (a missing RTC here).
#[test]
fn a_clean_stop_saves_the_clock_in_the_rtc() {
    let none = tempdir("clock-rtc").join("rtc0");
    assert!(recorderd::sys::save_clock(&none).is_err());
}

#[test]
fn rtc_fields_are_struct_rtc_time() {
    use recorderd::sys::rtc_fields;
    // 2026-12-20 14:07:19 UTC, a Sunday, day 353 of the year (0-based).
    assert_eq!(
        rtc_fields(1_797_775_639),
        [19, 7, 14, 20, 11, 126, 0, 353, 0]
    );
    assert_eq!(rtc_fields(0), [0, 0, 0, 1, 0, 70, 4, 0, 0]);
    // 2024-02-29 (leap day) 23:59:59, a Thursday.
    assert_eq!(
        rtc_fields(1_709_251_199),
        [59, 59, 23, 29, 1, 124, 4, 59, 0]
    );
    // 2028-03-01 00:00:00, after a leap February.
    assert_eq!(rtc_fields(1_835_481_600), [0, 0, 0, 1, 2, 128, 3, 60, 0]);
}
