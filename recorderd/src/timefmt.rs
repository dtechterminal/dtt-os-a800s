//! Calendar conversions between Unix seconds and the clip-name wall time
//! ([`dtt_core::media::LocalTime`]). dtt-core has the algorithm privately (`time.rs`); the
//! report proposes exporting `LocalTime::from_unix` / `to_unix` from core.

use dtt_core::media::LocalTime;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Wall time of Unix seconds `t` (already shifted by the UTC offset). Clamped to the years
/// clip names allow (1000–9999).
pub fn unix_to_local(t: i64) -> LocalTime {
    let t = t.clamp(-30_610_224_000, 253_402_300_799);
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    LocalTime {
        year: y as u16,
        month: m as u8,
        day: d as u8,
        hour: (s / 3600) as u8,
        minute: (s % 3600 / 60) as u8,
        second: (s % 60) as u8,
    }
}

/// Unix seconds of a wall time read as UTC.
pub fn local_to_unix(t: &LocalTime) -> i64 {
    days_from_civil(i64::from(t.year), i64::from(t.month), i64::from(t.day)) * 86_400
        + i64::from(t.hour) * 3600
        + i64::from(t.minute) * 60
        + i64::from(t.second)
}

/// RFC 3339 of UTC microseconds (whole seconds).
pub fn rfc3339_us(utc_us: i64) -> String {
    dtt_core::time::format_rfc3339(utc_us.div_euclid(1_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        for t in [0i64, 1_797_584_400, 951_782_400, 4_102_444_799] {
            assert_eq!(local_to_unix(&unix_to_local(t)), t);
        }
        assert_eq!(
            unix_to_local(1_797_584_400).to_string(),
            "2026-12-18T09:00:00"
        );
    }
}
