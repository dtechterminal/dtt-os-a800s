//! CAMERA-ISSUES A49: in switch boots clips were named a time-zone offset ahead. camweb sets
//! the system clock to local wall time (as cardv and the stock UI need it) and tells recorderd
//! the offset, which recorderd added again. The system clock holds local time once camweb has
//! set it in this boot, and the RTC's UTC before that (U10): recorderd takes the offset off the
//! clock only in the boot camweb set it in, and adds it once for clip names.

mod common;

use std::time::{SystemTime, UNIX_EPOCH};

use common::tempdir;
use recorderd::engine::Command;
use recorderd::hal::Clock;
use recorderd::hal::sim::SystemClock;
use serde_json::json;

const IST: i64 = 19_800;

fn time(offset: i64) -> Command {
    serde_json::from_value(json!({"op": "time", "utc_offset_s": offset, "source": "phone"}))
        .unwrap()
}

#[test]
fn the_offset_comes_off_the_clock_only_in_the_boot_camweb_set_it() {
    let dir = tempdir("clock-zone");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(2);
    spec.boot_id = "boot-1".into();

    // Fresh boot, the clock never set by camweb: it is the RTC's UTC.
    let mut env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    assert_eq!(env.clock.local_offset_s(), 0);
    // camweb sets the clock to local time and tells recorderd the zone.
    let r = env.engine.command(time(IST));
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(env.clock.local_offset_s(), IST);
    drop(env);

    // recorderd restarts in the same boot: the clock still holds local time.
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    assert_eq!(env.clock.local_offset_s(), IST);
    drop(env);

    // After a reboot the clock is the RTC's UTC again; the zone still names the clips.
    spec.boot_id = "boot-2".into();
    let mut env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    assert_eq!(env.clock.local_offset_s(), 0);
    let r = env.engine.command(time(-3600));
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(env.clock.local_offset_s(), -3600);
}

#[test]
fn the_system_clock_reads_utc_as_local_time_minus_the_offset() {
    let clock = SystemClock::default();
    let sys = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as i64
    };
    let close = |a: i64, b: i64| (a - b).abs() < 2_000_000;
    assert!(close(clock.utc_us_at(clock.mono_us()), sys()));
    clock.set_local_offset_s(IST);
    assert!(close(
        clock.utc_us_at(clock.mono_us()),
        sys() - IST * 1_000_000
    ));
    // An earlier instant on the monotonic clock is that much earlier in UTC.
    let now = clock.mono_us();
    let back = now.min(1_000_000);
    let d = clock.utc_us_at(now) - clock.utc_us_at(now - back);
    assert!((d - back as i64).abs() < 100_000, "{d} vs {back}");
}
