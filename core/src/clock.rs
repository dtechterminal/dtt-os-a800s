//! The camera clock convention (docs/CONTRACTS.md "Camera clock"), shared by camweb, recorderd
//! and the tests of the shell and the cardv start script:
//!
//! - The system clock holds **UTC** in every boot type, from boot (the RTC, which holds UTC) to
//!   shutdown. Whoever sets it (camweb for `PUT /api/v1/time`, recorderd from a GPS fix) sets
//!   UTC, and writes the RTC too when that was far off ([`rtc_write`]), so the next boot starts
//!   right without a phone. recorderd writes the RTC at each clean stop.
//! - The time-zone offset is kept in one file, [`ZONE_FILE`] (written by camweb, synced, so it
//!   survives a reboot or power cut). Everything that shows or names local time adds it: the
//!   shell's clock and dates, recorderd's clip names and burn-in, and cardv, which gets it as
//!   `TZ` when it starts (`/usr/sbin/dtt-watermark`, [`posix_tz`]) and names and stamps with
//!   `localtime()`.
//! - GPS corrects the clock when it is off by more than [`GPS_STEP_S`] ([`gps_step`]).

use std::io;
use std::path::Path;

/// The zone file: the offset in seconds east of UTC as one decimal integer and a newline
/// (`19800` for India). camweb's data directory, which root (recorderd, the shell, the cardv
/// start script) can read.
pub const ZONE_FILE: &str = "/data/camweb/utc_offset_s";

/// The widest offset in use (±14 h).
pub const MAX_OFFSET_S: i64 = 14 * 3600;

/// Before 2024-01-01 the clock was never set (API.md §2.2).
pub const VALID_AFTER_S: i64 = 1_704_067_200;

/// How far the clock may be from GPS time before a fix corrects it (s). The same margin as
/// `PUT /time`'s rule for a GPS-disciplined clock (API.md §10.3): NMEA sentences arrive up to
/// about a second after their fix.
pub const GPS_STEP_S: i64 = 2;

/// How far the clock may be off when it is set before the RTC is written with it (s).
pub const RTC_STEP_S: i64 = 10;

/// The offset from the zone file's text: a whole number of seconds within ±14 h.
pub fn parse_offset(text: &str) -> Option<i64> {
    text.trim()
        .parse::<i64>()
        .ok()
        .filter(|o| o.abs() <= MAX_OFFSET_S)
}

/// The zone file's offset; `None` when it is missing or not valid.
pub fn read_offset(path: &Path) -> Option<i64> {
    parse_offset(&read_small(path, 64)?)
}

/// A small text file that may be another user's: root services read files in directories of
/// unprivileged ones, which could leave anything at the path. `None` at once, without blocking,
/// for a link, a FIFO, a device, or more than `max` bytes.
pub fn read_small(path: &Path, max: u64) -> Option<String> {
    use std::io::Read as _;
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK: opening a FIFO does not wait for its writer. std adds O_CLOEXEC.
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = open.open(path).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    f.take(max + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= max).then_some(text)
}

/// Writes the zone file through a temporary file, synced before and after the rename, so a
/// power cut leaves the old offset or the new one.
pub fn write_offset(path: &Path, offset_s: i64) -> io::Result<()> {
    use std::io::Write as _;
    if offset_s.abs() > MAX_OFFSET_S {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "offset beyond ±14 h",
        ));
    }
    if read_offset(path) == Some(offset_s) {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(format!("{offset_s}\n").as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    if let Some(d) = path.parent() {
        std::fs::File::open(d)?.sync_all()?;
    }
    Ok(())
}

/// The POSIX `TZ` value for an offset east of UTC (`DTT-5:30` for +5:30: POSIX counts west):
/// what `/usr/sbin/dtt-watermark` exports for cardv, whose `localtime()` then gives local time.
pub fn posix_tz(offset_s: i64) -> String {
    let (sign, a) = if offset_s < 0 {
        ("+", -offset_s)
    } else {
        ("-", offset_s)
    };
    if a == 0 {
        return "DTT0".into();
    }
    format!("DTT{sign}{}:{:02}", a / 3600, a % 3600 / 60)
}

/// Whether a GPS fix should step the clock: the clock was never set, or it is more than
/// [`GPS_STEP_S`] from GPS time. `clock_s` is the system clock when the fix's sentence arrived,
/// `gps_s` the fix's UTC time. A GPS time before 2024 (a receiver without a valid almanac or
/// a week rollover) never steps it.
pub fn gps_step(clock_s: i64, gps_s: i64) -> bool {
    gps_s >= VALID_AFTER_S && (clock_s < VALID_AFTER_S || (gps_s - clock_s).abs() > GPS_STEP_S)
}

/// Whether setting the clock from `clock_s` to `new_s` should also write the RTC: the clock was
/// never set, or it was more than [`RTC_STEP_S`] off.
///
/// The camera's RTC driver (`ms_rtcpwc`) waits in busy loops with interrupts off for every read
/// and write, which costs one or two frames of the recording on either core (CAMERA-ISSUES R21).
/// The clock starts from the RTC, so what it is off by is what the RTC is off by: a few seconds
/// can wait for the recorder's stop, or for the boot that finds them grown past the margin.
pub fn rtc_write(clock_s: i64, new_s: i64) -> bool {
    clock_s < VALID_AFTER_S || (new_s - clock_s).abs() > RTC_STEP_S
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_and_tz() {
        assert_eq!(parse_offset("19800\n"), Some(19_800));
        assert_eq!(parse_offset(" -12600 "), Some(-12_600));
        assert_eq!(parse_offset("50400"), Some(50_400));
        assert_eq!(parse_offset("50401"), None);
        assert_eq!(parse_offset("5:30"), None);
        assert_eq!(parse_offset(""), None);
        assert_eq!(posix_tz(19_800), "DTT-5:30");
        assert_eq!(posix_tz(0), "DTT0");
        assert_eq!(posix_tz(-12_600), "DTT+3:30");
        assert_eq!(posix_tz(-36_000), "DTT+10:00");
        assert_eq!(posix_tz(20_700), "DTT-5:45");
        assert_eq!(posix_tz(50_400), "DTT-14:00");
    }

    /// The RTC is written when it was never set or is far off, not for the second or two a
    /// phone or GPS corrects at every start (each write costs frames: CAMERA-ISSUES R21).
    #[test]
    fn the_rtc_is_written_only_when_it_was_far_off() {
        let now = 1_797_775_639;
        assert!(!rtc_write(now, now));
        assert!(!rtc_write(now - 10, now));
        assert!(!rtc_write(now + 10, now));
        assert!(rtc_write(now - 11, now));
        assert!(rtc_write(now + 11, now));
        // Lost its time (2000-01-01), also when it is set to a time as old.
        assert!(rtc_write(946_684_800, now));
        assert!(rtc_write(946_684_800, 946_684_801));
    }

    #[test]
    fn zone_file_round_trip() {
        let dir = std::env::temp_dir().join(format!("dtt-zone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("utc_offset_s");
        assert_eq!(read_offset(&p), None);
        write_offset(&p, 19_800).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "19800\n");
        assert_eq!(read_offset(&p), Some(19_800));
        write_offset(&p, -3600).unwrap();
        assert_eq!(read_offset(&p), Some(-3600));
        assert!(write_offset(&p, 60_000).is_err());
        assert_eq!(read_offset(&p), Some(-3600));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What an unprivileged owner of the directory could leave there: `None` at once.
    #[cfg(unix)]
    #[test]
    fn planted_files_are_refused_without_blocking() {
        let dir = std::env::temp_dir().join(format!("dtt-planted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (fifo, link, big, good) = (
            dir.join("fifo"),
            dir.join("link"),
            dir.join("big"),
            dir.join("good"),
        );
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        std::fs::write(&good, "19800\n").unwrap();
        std::os::unix::fs::symlink(&good, &link).unwrap();
        // Valid but for its size: digits of a small number behind a megabyte of spaces.
        std::fs::write(&big, format!("{}19800", " ".repeat(1 << 20))).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let paths = [fifo.clone(), link, big, dir.clone(), good.clone()];
        std::thread::spawn(move || {
            let _ = tx.send(paths.map(|p| read_offset(&p)));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("read_offset blocked");
        assert_eq!(got, [None, None, None, None, Some(19_800)]);

        assert_eq!(read_small(&good, 6).as_deref(), Some("19800\n"));
        assert_eq!(read_small(&good, 5), None);
        // Writing the offset replaces what was planted.
        write_offset(&fifo, 3600).unwrap();
        assert_eq!(read_offset(&fifo), Some(3600));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gps_steps_only_a_wrong_clock() {
        let t = 1_797_775_639; // 2026-12-20 14:07:19 UTC
        assert!(gps_step(1_000, t), "never set (RTC lost)");
        assert!(gps_step(t + 19_800, t), "the clock held local time");
        assert!(gps_step(t - 3, t));
        assert!(!gps_step(t - 2, t), "within the margin");
        assert!(!gps_step(t + 1, t));
        assert!(!gps_step(t, 1_000), "a GPS time before 2024 never steps");
    }
}
