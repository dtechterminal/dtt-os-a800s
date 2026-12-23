//! Operating-system helpers: libc calls the Go version made through
//! `syscall`, Go-style error text, and calendar/time formatting without a
//! date library.

use std::ffi::CString;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// The errno text Go prints ("no such file or directory"), from an io::Error.
pub fn go_errno(e: &io::Error) -> String {
    let s = e.to_string();
    let s = match s.find(" (os error ") {
        Some(i) => &s[..i],
        None => &s,
    };
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Go's *PathError text: "<op> <path>: <errno text>".
pub fn path_err(op: &str, path: &Path, e: &io::Error) -> String {
    format!("{op} {}: {}", path.display(), go_errno(e))
}

/// Free and total bytes of the filesystem holding `dir`.
pub fn sd_free_bytes(dir: &Path) -> io::Result<(u64, u64)> {
    let c = CString::new(dir.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)] // field widths differ between platforms
    let (frsize, avail, blocks) = (st.f_frsize as u64, st.f_bavail as u64, st.f_blocks as u64);
    Ok((avail * frsize, blocks * frsize))
}

/// sync(2).
pub fn sync() {
    // SAFETY: sync takes no arguments and cannot fail.
    unsafe { libc::sync() };
}

/// Writes UTC `unix` seconds to the RTC the kernel reads at boot (`RTC_SET_TIME` on
/// `/dev/rtc0`; group camweb, mdev.conf), so the next boot starts from the time the phone set
/// (docs/CONTRACTS.md "Camera clock").
pub fn write_rtc(unix: i64, rtc: &std::path::Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // _IOW('p', 0x0a, struct rtc_time): nine ints.
        const RTC_SET_TIME: u32 = 0x4024_700a;
        let f = std::fs::OpenOptions::new().write(true).open(rtc)?;
        let c = civil_from_unix(unix);
        let yday = days_from_civil(c.year, c.month, c.day) - days_from_civil(c.year, 1, 1);
        let tm: [libc::c_int; 9] = [
            c.sec as _,
            c.min as _,
            c.hour as _,
            c.day as _,
            (c.month - 1) as _,
            (c.year - 1900) as _,
            c.weekday as _,
            yday as _,
            0,
        ];
        // SAFETY: RTC_SET_TIME reads a struct rtc_time (nine ints) from the pointer.
        if unsafe { libc::ioctl(f.as_raw_fd(), RTC_SET_TIME as _, tm.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (unix, rtc);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Sets the system clock (settimeofday) to `unix` seconds.
pub fn set_clock(unix: i64) -> io::Result<()> {
    let tv = libc::timeval {
        tv_sec: unix as _,
        tv_usec: 0,
    };
    // SAFETY: `tv` is a valid timeval; a null timezone is allowed.
    if unsafe { libc::settimeofday(&tv, std::ptr::null()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A broken-down calendar time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
    /// 0 = Sunday.
    pub weekday: u32,
}

/// Days since 1970-01-01 for a proleptic Gregorian date (month 1-12).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// UTC calendar time of `unix` seconds.
pub fn civil_from_unix(unix: i64) -> Civil {
    let days = unix.div_euclid(86400);
    let secs = unix.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil {
        year,
        month,
        day,
        hour: (secs / 3600) as u32,
        min: (secs / 60 % 60) as u32,
        sec: (secs % 60) as u32,
        weekday: (days + 4).rem_euclid(7) as u32,
    }
}

pub fn unix_now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// Local calendar time (TZ / /etc/localtime, like Go's time.Local).
pub fn local_now() -> Civil {
    let t = unix_now();
    let tt = t as _; // time_t: 32-bit on armv7 musl (libc crate), fine until 2038
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to a time_t and a writable tm.
    if unsafe { libc::localtime_r(&tt, &mut tm) }.is_null() {
        return civil_from_unix(t);
    }
    Civil {
        year: i64::from(tm.tm_year) + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        min: tm.tm_min as u32,
        sec: tm.tm_sec as u32,
        weekday: tm.tm_wday as u32,
    }
}

impl Civil {
    /// "2006-01-02T15:04:05".
    pub fn iso(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.min, self.sec
        )
    }

    /// "2006-01-02 15:04:05".
    pub fn date_time(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.min, self.sec
        )
    }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const LONG_WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// http.TimeFormat: "Mon, 02 Jan 2006 15:04:05 GMT".
pub fn http_date(unix: i64) -> String {
    let c = civil_from_unix(unix);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[c.weekday as usize],
        c.day,
        MONTHS[c.month as usize - 1],
        c.year,
        c.hour,
        c.min,
        c.sec
    )
}

fn num(s: &str, digits: usize) -> Option<u32> {
    if s.len() != digits || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn month_num(s: &str) -> Option<u32> {
    MONTHS.iter().position(|m| *m == s).map(|i| i as u32 + 1)
}

fn hms(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.split(':');
    let h = num(it.next()?, 2)?;
    let m = num(it.next()?, 2)?;
    let sec = num(it.next()?, 2)?;
    if it.next().is_some() || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    Some((h, m, sec))
}

fn to_unix(y: i64, mo: u32, d: u32, (h, mi, s): (u32, u32, u32)) -> Option<i64> {
    let dim = [
        31,
        if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
            29
        } else {
            28
        },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&mo) || d < 1 || d > dim[mo as usize - 1] {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86400 + i64::from(h * 3600 + mi * 60 + s))
}

/// http.ParseTime: RFC 1123 (http.TimeFormat), RFC 850 and ANSI C formats.
pub fn parse_http_date(s: &str) -> Option<i64> {
    // Mon, 02 Jan 2006 15:04:05 GMT
    if let Some((wd, rest)) = s.split_once(", ")
        && WEEKDAYS.contains(&wd)
    {
        let f: Vec<&str> = rest.split(' ').collect();
        if f.len() == 5 && f[4] == "GMT" {
            return to_unix(
                num(f[2], 4)? as i64,
                month_num(f[1])?,
                num(f[0], 2)?,
                hms(f[3])?,
            );
        }
        return None;
    }
    // Monday, 02-Jan-06 15:04:05 GMT
    if let Some((wd, rest)) = s.split_once(", ")
        && LONG_WEEKDAYS.contains(&wd)
    {
        let f: Vec<&str> = rest.split(' ').collect();
        if f.len() == 3 && f[2] == "GMT" {
            let d: Vec<&str> = f[0].split('-').collect();
            if d.len() == 3 {
                let yy = i64::from(num(d[2], 2)?);
                let y = if yy >= 69 { 1900 + yy } else { 2000 + yy };
                return to_unix(y, month_num(d[1])?, num(d[0], 2)?, hms(f[1])?);
            }
        }
        return None;
    }
    // Mon Jan _2 15:04:05 2006
    let wd = s.get(..4)?;
    if !WEEKDAYS.iter().any(|w| format!("{w} ") == wd) {
        return None;
    }
    let rest = &s[4..];
    let mon = month_num(rest.get(..3)?)?;
    let rest = rest.get(3..)?.strip_prefix(' ')?;
    let (day, rest) = if let Some(r) = rest.strip_prefix(' ') {
        (num(r.get(..1)?, 1)?, r.get(1..)?)
    } else {
        (num(rest.get(..2)?, 2)?, rest.get(2..)?)
    };
    let rest = rest.strip_prefix(' ')?;
    let (t, y) = rest.split_once(' ')?;
    to_unix(i64::from(num(y, 4)?), mon, day, hms(t)?)
}

/// Unix seconds of a modification time (floored), or None at the Unix epoch
/// (Go treats both the zero time and the epoch as "no time").
pub fn mtime_secs(t: SystemTime) -> Option<i64> {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) if d.is_zero() => None,
        Ok(d) => Some(d.as_secs() as i64),
        Err(e) => {
            let d = e.duration();
            let s = d.as_secs() as i64;
            Some(if d.subsec_nanos() > 0 { -s - 1 } else { -s })
        }
    }
}

/// Milliseconds of a monotonic clock (CLOCK_MONOTONIC: since boot on Linux).
pub fn mono_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return 0;
    }
    (ts.tv_sec as u64) * 1000 + (ts.tv_nsec as u64) / 1_000_000
}
