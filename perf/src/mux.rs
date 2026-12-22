//! GPS sharing between the stock recorder and Performance mode (API.md §17.8, DECISIONS
//! D20): the pure parts. The runtime that owns the UART and the pty is [`crate::muxd`].
//!
//! - [`Decimator`] passes cardv only the epochs it always saw: those stamped `.000` and `.500`
//!   (the chip's default 2 Hz). Untimed sentences (GSA, GSV, TXT, VTG) follow the decision of
//!   the timed sentence before them; `TXT` always passes (antenna and chip messages). At 2 Hz
//!   it passes everything.
//! - [`rate_command`] builds the CASIC `$PCAS02` rate command. `$PCAS00` (save to flash) is
//!   never sent, so a power cycle restores the chip's default.
//! - [`CardvFilter`] splits what cardv writes to its pty into lines and drops `$PCAS00` and
//!   `$PCAS02` (the rate belongs to the mux) and talker sentences (pty echo); other
//!   proprietary commands go to the chip.

use crate::nmea;

/// Epoch period cardv keeps (the chip's default rate).
pub const KEEP_PERIOD_MS: u32 = 500;

/// Rates the mux accepts from clients, Hz.
pub const RATES_HZ: [u32; 3] = [2, 5, 10];

/// Rates above 10 Hz, only as the explicit "GPS only, high rate" profile (`rate 20 gps`). The
/// CASIC protocol and the AT6558R datasheet stop at 10 Hz (`$PCAS02,100`); 50 ms was
/// acknowledged by another AT6558 firmware (V4.2.0.3, binary CFG-RATE) but never counted. So
/// these are candidates for the camera check (docs/research/a800s-firmware.md "Above 10 Hz"),
/// not a promise: the mux's `measured_hz` says what the chip really does.
pub const HIGH_RATES_HZ: [u32; 2] = [20, 25];

/// Whether `hz` needs the high-rate profile.
pub fn is_high_rate(hz: u32) -> bool {
    HIGH_RATES_HZ.contains(&hz)
}

/// The sentence set cardv asked for on the camera (lab15 boot log): GGA, GLL, GSA every epoch,
/// GSV every second epoch, RMC; no VTG, ZDA or TXT. Put back after the high-rate profile when
/// cardv's own `$PCAS03` was not seen.
pub const CARDV_SENTENCES: &str = "PCAS03,1,1,1,2,1,0,0,0";

/// The high-rate profile's sentence set (CASIC field order GGA, GLL, GSA, GSV, RMC, VTG, ZDA,
/// TXT): GGA, GSA and RMC every epoch, GSV every fifth. About 260 bytes an epoch with a GPS-only
/// fix, so 20 Hz is about 5.2 KB/s and 25 Hz about 6.5 KB/s of the 11.5 KB/s a 115200 baud line
/// carries. GSV every fifth epoch still lands on cardv's `.000`/`.500` epochs at 20 Hz.
pub const HIGH_RATE_SENTENCES: &str = "PCAS03,1,0,1,5,1,0,0,0";

/// The sentence set without a cardv to feed, at `hz` (one of [`RATES_HZ`]): GGA and RMC every
/// epoch, GSA once a second (fix type, satellites used), GSV every tenth epoch (satellites in
/// view); no GLL, VTG, ZDA or TXT, which nothing here reads. The UART driver takes one
/// interrupt for every byte, each with a wake-up of a kernel worker, so bytes cost CPU: from
/// power-on the chip sends all of them, 6.1 KB/s at 10 Hz (camera, 22 Dec 2026: this set's GGA,
/// RMC and GSV with GSA every epoch took the whole camera from 37 to 30.5 % of both cores).
pub fn own_sentences(hz: u32) -> String {
    format!("PCAS03,1,0,{},10,1,0,0,0", hz.clamp(1, 10))
}

/// Whether [`own_sentences`] leaves this kind out: one that still comes says the chip did not
/// get the command, or has reset.
pub fn not_ours(kind: Option<&str>) -> bool {
    matches!(kind, Some("GLL" | "VTG" | "ZDA"))
}

/// The constellation mode of the high-rate profile (GPS only).
pub const HIGH_RATE_MODE: u8 = 1;

/// `$PCAS02,<period ms>*hh\r\n` for `hz` (one of [`RATES_HZ`] or [`HIGH_RATES_HZ`]).
/// Constellation modes (CASIC `$PCAS04,<n>`): name and number. `chip` sends nothing (the
/// chip keeps its own mode; GPS+BeiDou as observed on the A800S). Galileo is not in the CASIC
/// list this firmware is known to accept; the camera check (docs/research/a800s-firmware.md)
/// says whether it takes more.
pub const MODES: [(&str, u8); 7] = [
    ("gps", 1),
    ("bds", 2),
    ("gps_bds", 3),
    ("glonass", 4),
    ("gps_glonass", 5),
    ("bds_glonass", 6),
    ("gps_bds_glonass", 7),
];

/// The mode the A800S chip runs from power-on (GNGSA system ids 1 and 4 only).
pub const CHIP_MODE: u8 = 3;

/// `$PCAS04,<n>` for a mode number 1–7 (volatile: never followed by `$PCAS00`).
pub fn mode_command(n: u8) -> Option<String> {
    (1..=7)
        .contains(&n)
        .then(|| nmea::sentence(&format!("PCAS04,{n}")))
}

/// A mode's number by name (`chip` → None).
pub fn mode_number(name: &str) -> Option<u8> {
    MODES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// A probe a socket client may send to the chip (`pcas <body>` on the mux socket), for the camera
/// checks: `PCAS06,<0-9>` (identity queries, answered with `$GPTXT`) and `PCAS04,<1-15>`
/// (constellation values beyond the known 1–7, to look for Galileo). Volatile only: nothing
/// else passes, never `$PCAS00` (save) or a reset.
pub fn probe_command(body: &str) -> Option<String> {
    let (cmd, arg) = body.split_once(',')?;
    let n: u8 = arg.parse().ok()?;
    let ok = match cmd {
        "PCAS06" => n <= 9,
        "PCAS04" => (1..=15).contains(&n),
        _ => false,
    };
    ok.then(|| nmea::sentence(&format!("{cmd},{n}")))
}

/// The line speed a `$PCAS01,<n>` (CASIC: set the port's baud rate) asks for. cardv sends
/// `$PCAS01,5` at 9600 baud soon after it starts, then talks to the chip at 115200 (camera,
/// lab15). The checksum is not checked: cardv's own sentences carry made-up ones (`*00`).
pub fn pcas01_baud(line: &str) -> Option<u32> {
    let body = line.trim().strip_prefix('$')?;
    let body = body.split_once('*').map_or(body, |(b, _)| b);
    let arg = body.strip_prefix("PCAS01,")?;
    let n = arg.split(',').next()?;
    match n {
        "0" => Some(4800),
        "1" => Some(9600),
        "2" => Some(19200),
        "3" => Some(38400),
        "4" => Some(57600),
        "5" => Some(115200),
        _ => None,
    }
}

pub fn rate_command(hz: u32) -> Option<String> {
    (RATES_HZ.contains(&hz) || is_high_rate(hz))
        .then(|| nmea::sentence(&format!("PCAS02,{}", 1000 / hz)))
}

/// Chooses which sentences reach cardv.
#[derive(Debug)]
pub struct Decimator {
    keep: bool,
    cur_tod: Option<u32>,
    period_ms: u32,
    /// The chip's rate, for epochs without a time (no fix yet: `$GNRMC,,V,…`).
    rate_hz: u32,
    /// GGA or RMC, whichever came first: once an epoch, so it coming round again starts the
    /// next untimed epoch.
    marker: Option<String>,
    untimed_epoch: u64,
    /// Sentences passed / dropped (status counters).
    pub passed: u64,
    /// Sentences dropped.
    pub dropped: u64,
}

impl Default for Decimator {
    fn default() -> Self {
        Decimator::new(KEEP_PERIOD_MS)
    }
}

impl Decimator {
    /// Keeps epochs whose time of day is a multiple of `period_ms`.
    pub fn new(period_ms: u32) -> Decimator {
        Decimator {
            keep: true,
            cur_tod: None,
            period_ms: period_ms.max(1),
            rate_hz: 2,
            marker: None,
            untimed_epoch: 0,
            passed: 0,
            dropped: 0,
        }
    }

    /// The rate the chip runs at (the mux tells it on every change).
    pub fn set_rate(&mut self, hz: u32) {
        self.rate_hz = hz.max(1);
    }

    /// Whether `line` goes to cardv.
    pub fn pass(&mut self, line: &str) -> bool {
        let k = nmea::kind(line);
        if self.marker.is_none() && matches!(k, Some("GGA" | "RMC")) {
            self.marker = k.map(str::to_string);
        }
        if let Some(t) = nmea::time_of_day_ms(line) {
            if self.cur_tod != Some(t) {
                self.cur_tod = Some(t);
                self.keep = t % self.period_ms == 0;
            }
        } else if k.is_some() && k == self.marker.as_deref() {
            // An epoch with no time (no fix): keep one in rate / (1000 / period), so cardv still
            // gets about 2 Hz without a fix.
            let every = u64::from((self.rate_hz * self.period_ms / 1000).max(1));
            self.keep = self.untimed_epoch.is_multiple_of(every);
            self.untimed_epoch += 1;
            self.cur_tod = None;
        }
        let pass = self.keep || k == Some("TXT");
        if pass {
            self.passed += 1;
        } else {
            self.dropped += 1;
        }
        pass
    }
}

/// What to do with one line cardv wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardvWrite {
    /// Send to the chip.
    Forward(String),
    /// Dropped (rate or save command); the reason for the log.
    Dropped(String),
}

/// Splits cardv's writes into lines (at most 256 bytes each) and decides each one.
#[derive(Debug, Default)]
pub struct CardvFilter {
    buf: Vec<u8>,
}

impl CardvFilter {
    /// Feeds bytes; returns complete lines with their decision.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<CardvWrite> {
        let mut out = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.buf).trim_end().to_string();
                self.buf.clear();
                if !line.is_empty() {
                    out.push(decide(&line));
                }
            } else if self.buf.len() < 256 {
                self.buf.push(b);
            }
        }
        out
    }
}

fn decide(line: &str) -> CardvWrite {
    match nmea::kind(line) {
        Some("PCAS00") => CardvWrite::Dropped(format!("save to flash refused: {line}")),
        Some("PCAS02") => CardvWrite::Dropped(format!("rate belongs to the mux: {line}")),
        Some("PCAS04") => CardvWrite::Dropped(format!("constellations belong to the mux: {line}")),
        // Only proprietary commands go to the chip: talker sentences coming back are our own
        // NMEA echoed by the pty when cardv leaves ECHO on.
        _ if !line.starts_with("$P") => CardvWrite::Dropped(format!("not a command: {line}")),
        _ => CardvWrite::Forward(format!("{line}\r\n")),
    }
}

/// Splits a byte stream into NMEA lines (CR LF or LF), dropping lines over 120 bytes and
/// anything not starting with `$` (line noise at power-up).
#[derive(Debug, Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
    overlong: bool,
}

impl LineSplitter {
    /// Feeds bytes; calls `f` with each complete line (without the line ending).
    pub fn push(&mut self, bytes: &[u8], mut f: impl FnMut(&str)) {
        for &b in bytes {
            if b == b'$' {
                // A `$` always starts a sentence: drop whatever came before it.
                self.buf.clear();
                self.overlong = false;
            }
            if b == b'\n' {
                if !self.overlong
                    && let Ok(s) = std::str::from_utf8(&self.buf)
                {
                    let s = s.trim_end_matches('\r');
                    if s.starts_with('$') {
                        f(s);
                    }
                }
                self.buf.clear();
                self.overlong = false;
            } else if self.buf.len() >= 120 {
                self.overlong = true;
            } else {
                self.buf.push(b);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcas01_speeds() {
        assert_eq!(pcas01_baud("$PCAS01,5*19\r\n"), Some(115200));
        assert_eq!(pcas01_baud("$PCAS01,1*1D"), Some(9600));
        assert_eq!(pcas01_baud("$PCAS01,0"), Some(4800));
        for bad in [
            "$PCAS01,6*1A",
            "$PCAS02,500*1A",
            "PCAS01,5",
            "$PCAS01,*00",
            "$PCAS011,5",
        ] {
            assert_eq!(pcas01_baud(bad), None, "{bad}");
        }
    }

    #[test]
    fn probes_are_limited() {
        assert_eq!(
            probe_command("PCAS06,0").unwrap(),
            nmea::sentence("PCAS06,0")
        );
        assert!(probe_command("PCAS04,9").is_some());
        for bad in [
            "PCAS00",
            "PCAS00,0",
            "PCAS10,0",
            "PCAS04,0",
            "PCAS04,16",
            "PCAS06,x",
            "PCAS02,100",
            "PCAS04,9,1",
        ] {
            assert!(probe_command(bad).is_none(), "{bad}");
        }
    }

    fn epoch(t: &str) -> Vec<String> {
        vec![
            nmea::sentence(&format!("GNRMC,{t},V,,,,,,,191226,,,N,V")),
            nmea::sentence(&format!("GNGGA,{t},,,,,0,00,25.5,,,,,,")),
            nmea::sentence(&format!("GNGLL,,,,,{t},V,N")),
            nmea::sentence("GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,1"),
            nmea::sentence("GPGSV,1,1,00,0"),
        ]
    }

    #[test]
    fn ten_hz_becomes_two_hz() {
        let mut d = Decimator::default();
        let mut kept = vec![];
        for i in 0..20 {
            let t = format!("1015{:02}.{}00", i / 10, i % 10);
            for l in epoch(&t) {
                if d.pass(&l) {
                    kept.push(l);
                }
            }
        }
        // 20 epochs at 10 Hz = 2 s → 4 epochs of 5 sentences.
        assert_eq!(kept.len(), 20);
        let times: Vec<u32> = kept
            .iter()
            .filter_map(|l| nmea::time_of_day_ms(l))
            .collect();
        assert!(times.iter().all(|t| t % 500 == 0), "{times:?}");
        assert_eq!(d.dropped, 80);
    }

    #[test]
    fn twenty_hz_becomes_two_hz() {
        let mut d = Decimator::default();
        d.set_rate(20);
        let mut kept = 0;
        for i in 0..40 {
            let t = format!("1015{:02}.{:03}", i / 20, (i % 20) * 50);
            kept += epoch(&t).iter().filter(|l| d.pass(l)).count();
        }
        // 2 s → the four .000/.500 epochs.
        assert_eq!(kept, 20);
    }

    #[test]
    fn untimed_epochs_are_counted() {
        // No fix yet: RMC and GGA carry no time. cardv still gets about 2 Hz.
        let untimed = || {
            vec![
                nmea::sentence("GNGGA,,,,,,0,00,25.5,,,,,,"),
                nmea::sentence("GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,1"),
                nmea::sentence("GNRMC,,V,,,,,,,,,,N,V"),
            ]
        };
        for (hz, epochs, want) in [(10, 20, 4), (20, 40, 4), (2, 6, 6)] {
            let mut d = Decimator::default();
            d.set_rate(hz);
            let mut kept_rmc = 0;
            for _ in 0..epochs {
                for l in untimed() {
                    if d.pass(&l) && l.starts_with("$GNRMC") {
                        kept_rmc += 1;
                    }
                }
            }
            assert_eq!(kept_rmc, want, "{hz} Hz");
        }
    }

    #[test]
    fn two_hz_passes_everything_and_txt_always() {
        let mut d = Decimator::default();
        for t in ["101500.000", "101500.500", "101501.000"] {
            for l in epoch(t) {
                assert!(d.pass(&l));
            }
        }
        assert!(!d.pass(&nmea::sentence("GNRMC,101501.100,V,,,,,,,191226,,,N,V")));
        assert!(d.pass(&nmea::sentence("GPTXT,01,01,01,ANTENNA OPEN")));
        assert!(!d.pass(&nmea::sentence("GPGSV,1,1,00,0")));
    }

    #[test]
    fn rate_commands() {
        assert_eq!(rate_command(10).unwrap(), "$PCAS02,100*1E\r\n");
        assert_eq!(rate_command(2).unwrap(), "$PCAS02,500*1A\r\n");
        assert_eq!(rate_command(20).unwrap(), nmea::sentence("PCAS02,50"));
        assert_eq!(rate_command(25).unwrap(), nmea::sentence("PCAS02,40"));
        assert!(rate_command(15).is_none() && rate_command(50).is_none());
        assert!(is_high_rate(20) && !is_high_rate(10));
        assert_eq!(mode_command(7).unwrap(), nmea::sentence("PCAS04,7"));
        assert!(mode_command(0).is_none() && mode_command(8).is_none());
        assert_eq!(mode_number("gps_bds_glonass"), Some(7));
        assert_eq!(mode_number("chip"), None);
    }

    #[test]
    fn cardv_writes() {
        let mut f = CardvFilter::default();
        let out =
            f.push(b"$PCAS02,1000*2E\r\n$PCAS00*01\r\n$PCAS06,0*1B\r\n$GNRMC,echo*00\r\npartial");
        assert!(matches!(out[0], CardvWrite::Dropped(_)));
        assert!(matches!(out[1], CardvWrite::Dropped(_)));
        assert_eq!(out[2], CardvWrite::Forward("$PCAS06,0*1B\r\n".into()));
        assert!(matches!(out[3], CardvWrite::Dropped(_)));
        assert_eq!(out.len(), 4);
        assert_eq!(f.push(b"\n").len(), 1);
    }

    #[test]
    fn splitter() {
        let mut s = LineSplitter::default();
        let mut got = vec![];
        s.push(b"\x00\xff$GNRMC,1*00\r\n$GN", |l| got.push(l.to_string()));
        s.push(b"GGA,2*00\nnoise\n", |l| got.push(l.to_string()));
        let mut long = vec![b'A'; 200];
        long[0] = b'$';
        s.push(&long, |l| got.push(l.to_string()));
        s.push(b"\n$OK*00\n", |l| got.push(l.to_string()));
        assert_eq!(got, ["$GNRMC,1*00", "$GNGGA,2*00", "$OK*00"]);
    }
}
