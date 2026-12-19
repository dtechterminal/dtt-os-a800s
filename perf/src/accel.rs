//! The A800S accelerometer, an mCube MC3413 on i2c-2 at 0x4c (docs/research/a800s-firmware.md,
//! "GPS and motion sensors"), shared with the stock `comGsnr.ko` driver.
//!
//! Register meanings are from the MC3413 datasheet (APS-048-0029 v1.7, §11):
//!
//! | Reg | Read on the camera | Meaning |
//! |---|---|---|
//! | `0x07` MODE | `0xc1` | OPCON `01` = WAKE; IPP 1 (interrupt pin push-pull); IAH 1 (active high) |
//! | `0x08` SRTFR | `0x00` | RATE `0000` = 32 Hz output data rate; tap features off |
//! | `0x20` OUTCFG | `0x04` | RANGE `000` = ±2 g; RES `100` = 12 bits → 1024 LSB/g |
//! | `0x3B` PCODE | `0x10` | product code `0001xxx0` (MC3413 family) |
//!
//! Samples are `XOUT_EX`…`ZOUT_EX` (`0x0D`–`0x12`): little-endian 16-bit two's complement,
//! sign-extended from the configured resolution, all three axes latched together while one
//! I2C transfer lasts. perfd reads them in one combined write-then-read transfer
//! (`I2C_RDWR`, repeated start), so the driver's own accesses cannot change the register
//! pointer between the address write and the read. It never writes a register.
//!
//! ±2 g full scale clips any axis above 2 g: enough for braking and cornering (≈1 g) plus
//! gravity on one axis, not for kerb strikes. Zero-g offset is ±80 mg typical, so g values are
//! taken relative to the gravity vector measured while standing ([`Model`]).

use dtt_core::performance::G;

/// I2C bus device.
pub const BUS: &str = "/dev/i2c-2";
/// 7-bit address.
pub const ADDR: u16 = 0x4c;
/// MODE register.
pub const REG_MODE: u8 = 0x07;
/// SRTFR register.
pub const REG_SRTFR: u8 = 0x08;
/// First sample register (XOUT_EX_L).
pub const REG_XOUT_EX_L: u8 = 0x0d;
/// OUTCFG register.
pub const REG_OUTCFG: u8 = 0x20;
/// PCODE register.
pub const REG_PCODE: u8 = 0x3b;

/// The chip's configuration as decoded from its registers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChipConfig {
    /// Full scale, ±g.
    pub range_g: f64,
    /// Resolution in bits.
    pub bits: u8,
    /// Output data rate.
    pub rate_hz: f64,
    /// In WAKE (sampling).
    pub wake: bool,
}

impl ChipConfig {
    /// Decodes MODE, SRTFR and OUTCFG. `None` for reserved values.
    pub fn decode(mode: u8, srtfr: u8, outcfg: u8) -> Option<ChipConfig> {
        let range_g = match (outcfg >> 4) & 0x7 {
            0 => 2.0,
            1 => 4.0,
            2 => 8.0,
            3 => 16.0,
            4 => 12.0,
            _ => return None,
        };
        let bits = match outcfg & 0x7 {
            0 => 6,
            1 => 7,
            2 => 8,
            3 => 10,
            4 => 12,
            5 => 14,
            _ => return None,
        };
        let rate_hz = match srtfr & 0xf {
            0 => 32.0,
            1 => 16.0,
            2 => 8.0,
            3 => 4.0,
            4 => 2.0,
            5 => 1.0,
            6 => 0.5,
            7 => 0.25,
            8 => 64.0,
            9 => 128.0,
            10 => 256.0,
            _ => return None,
        };
        Some(ChipConfig {
            range_g,
            bits,
            rate_hz,
            wake: mode & 0x3 == 0x1,
        })
    }

    /// Counts per g.
    pub fn lsb_per_g(&self) -> f64 {
        f64::from(1u32 << self.bits) / (2.0 * self.range_g)
    }

    /// The six sample bytes (X, Y, Z, low byte first) in g.
    pub fn sample(&self, raw: &[u8; 6]) -> [f64; 3] {
        let k = self.lsb_per_g();
        let axis = |i: usize| f64::from(i16::from_le_bytes([raw[i], raw[i + 1]])) / k;
        [axis(0), axis(2), axis(4)]
    }
}

/// True for an MC3413-family product code (`0001xxx0`).
pub fn product_ok(pcode: u8) -> bool {
    pcode & 0xf1 == 0x10
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn scale(a: [f64; 3], k: f64) -> [f64; 3] {
    [a[0] * k, a[1] * k, a[2] * k]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// `absent`, `calibrating` or `ready` (API.md §17.1 `accel.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccelState {
    /// No chip (or not readable).
    Absent,
    /// Needs a standing car to measure gravity.
    Calibrating,
    /// Gravity known: g values are relative to it.
    Ready,
}

/// Samples needed (standing) to measure gravity: 1 s at 32 Hz.
const GRAVITY_SAMPLES: usize = 32;
/// Largest spread of a standing window, g.
const STILL_SPREAD_G: f64 = 0.03;
/// Evidence needed before the forward axis is trusted: Σ (GPS accel in g)² over learning
/// samples. 1.0 ≈ 25 fixes of 0.2 g.
const AXIS_EVIDENCE: f64 = 1.0;
/// Agreement between the learned axis and the samples (normalised correlation).
const AXIS_MIN_CORR: f64 = 0.8;

/// Mounting model: the gravity vector (measured standing) and the car's forward axis (learned
/// by correlating horizontal acceleration with the GPS speed change).
#[derive(Debug, Clone)]
pub struct Model {
    present: bool,
    window: Vec<[f64; 3]>,
    up: Option<[f64; 3]>,
    fwd_acc: [f64; 3],
    evidence: f64,
    h_energy: f64,
    fwd: Option<[f64; 3]>,
}

impl Model {
    /// A model for a present (`true`) or absent chip.
    pub fn new(present: bool) -> Model {
        Model {
            present,
            window: Vec::with_capacity(GRAVITY_SAMPLES),
            up: None,
            fwd_acc: [0.0; 3],
            evidence: 0.0,
            h_energy: 0.0,
            fwd: None,
        }
    }

    /// State for `performance.accel.state`.
    pub fn state(&self) -> AccelState {
        match (self.present, self.up.is_some()) {
            (false, _) => AccelState::Absent,
            (true, false) => AccelState::Calibrating,
            (true, true) => AccelState::Ready,
        }
    }

    /// The forward axis is known.
    pub fn axis_learned(&self) -> bool {
        self.fwd.is_some()
    }

    /// Feeds a raw sample in g; `standing` when GPS says the car is still.
    pub fn on_sample(&mut self, a: [f64; 3], standing: bool) {
        if !standing {
            self.window.clear();
            return;
        }
        self.window.push(a);
        if self.window.len() < GRAVITY_SAMPLES {
            return;
        }
        let n = self.window.len() as f64;
        let mean = scale(
            self.window.iter().fold([0.0; 3], |s, v| add(s, *v)),
            1.0 / n,
        );
        let spread = self
            .window
            .iter()
            .map(|v| norm(sub(*v, mean)))
            .fold(0.0, f64::max);
        self.window.clear();
        let m = norm(mean);
        if spread > STILL_SPREAD_G || !(0.8..1.2).contains(&m) {
            return;
        }
        let up = scale(mean, 1.0 / m);
        if let Some(old) = self.up
            && dot(old, up) < 0.996
        {
            // The camera was moved (more than ~5°): learn the axis again.
            self.fwd = None;
            self.fwd_acc = [0.0; 3];
            self.evidence = 0.0;
            self.h_energy = 0.0;
        }
        self.up = Some(up);
    }

    /// The horizontal dynamic acceleration (g) of a raw sample, once gravity is known.
    pub fn horizontal(&self, a: [f64; 3]) -> Option<[f64; 3]> {
        let up = self.up?;
        // Remove the gravity reading, then any vertical part (bumps).
        let dynamic = sub(a, up);
        Some(sub(dynamic, scale(up, dot(dynamic, up))))
    }

    /// Learning: `h` is the mean horizontal acceleration (g) over a GPS fix interval and
    /// `gps_g` the GPS speed change over it (g). Only strong, moving samples count.
    pub fn learn(&mut self, h: [f64; 3], gps_g: f64, speed_mps: f64) {
        if self.up.is_none() || speed_mps < 3.0 || gps_g.abs() < 0.1 {
            return;
        }
        self.fwd_acc = add(self.fwd_acc, scale(h, gps_g));
        self.evidence += gps_g * gps_g;
        self.h_energy += dot(h, h);
        let n = norm(self.fwd_acc);
        let corr = n / (self.evidence * self.h_energy).sqrt().max(1e-9);
        if self.evidence >= AXIS_EVIDENCE && corr >= AXIS_MIN_CORR && n > 0.0 {
            self.fwd = Some(scale(self.fwd_acc, 1.0 / n));
        }
    }

    /// Longitudinal (positive = speeding up) and lateral (positive = to the left) g of a raw
    /// sample, once the axis is learned.
    pub fn long_lat(&self, a: [f64; 3]) -> Option<(f64, f64)> {
        let h = self.horizontal(a)?;
        let fwd = self.fwd?;
        let left = cross(self.up?, fwd);
        Some((dot(h, fwd), dot(h, left)))
    }
}

/// g from a speed change: `(v1 - v0) / dt / G`.
pub fn gps_g(v0: f64, v1: f64, dt: f64) -> Option<f64> {
    (dt > 0.0).then(|| (v1 - v0) / dt / G)
}

/// Reads samples from the chip on Linux (`/dev/i2c-N`, combined transfers, no writes).
#[cfg(target_os = "linux")]
pub mod i2c {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;

    use super::ChipConfig;

    const I2C_SLAVE_FORCE: libc::c_ulong = 0x0706;
    const I2C_RDWR: libc::c_ulong = 0x0707;
    const I2C_M_RD: u16 = 0x0001;

    #[repr(C)]
    struct Msg {
        addr: u16,
        flags: u16,
        len: u16,
        buf: *mut u8,
    }

    #[repr(C)]
    struct RdwrData {
        msgs: *mut Msg,
        nmsgs: u32,
    }

    /// The chip on one bus.
    pub struct Chip {
        f: File,
        addr: u16,
        /// The adapter refused combined transfers: plain write then read after
        /// `I2C_SLAVE_FORCE` (not atomic against the driver's own accesses).
        pub split: bool,
        /// Decoded configuration (read once at open).
        pub cfg: ChipConfig,
    }

    impl Chip {
        /// Opens the bus and checks the product code and configuration.
        pub fn open(bus: &str, addr: u16) -> io::Result<Chip> {
            let f = OpenOptions::new().read(true).write(true).open(bus)?;
            let mut c = Chip {
                f,
                addr,
                split: false,
                cfg: ChipConfig {
                    range_g: 2.0,
                    bits: 12,
                    rate_hz: 32.0,
                    wake: true,
                },
            };
            let pcode = c.read(super::REG_PCODE, 1)?[0];
            if !super::product_ok(pcode) {
                return Err(io::Error::other(format!("product code {pcode:#04x}")));
            }
            let mode = c.read(super::REG_MODE, 1)?[0];
            let srtfr = c.read(super::REG_SRTFR, 1)?[0];
            let outcfg = c.read(super::REG_OUTCFG, 1)?[0];
            c.cfg = ChipConfig::decode(mode, srtfr, outcfg).ok_or_else(|| {
                io::Error::other(format!(
                    "unknown configuration {mode:#04x} {srtfr:#04x} {outcfg:#04x}"
                ))
            })?;
            Ok(c)
        }

        /// One write-register-then-read transfer.
        pub fn read(&mut self, reg: u8, n: usize) -> io::Result<Vec<u8>> {
            if self.split {
                return self.read_split(reg, n);
            }
            match self.read_combined(reg, n) {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EOPNOTSUPP) | Some(libc::ENOTTY) | Some(libc::EINVAL)
                    ) =>
                {
                    self.split = true;
                    self.read_split(reg, n)
                }
                r => r,
            }
        }

        fn read_split(&mut self, reg: u8, n: usize) -> io::Result<Vec<u8>> {
            use std::io::{Read, Write};
            // SAFETY: plain ioctl with an integer argument.
            let rc = unsafe {
                libc::ioctl(
                    self.f.as_raw_fd(),
                    I2C_SLAVE_FORCE as _,
                    libc::c_ulong::from(self.addr),
                )
            };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            self.f.write_all(&[reg])?;
            let mut out = vec![0u8; n];
            self.f.read_exact(&mut out)?;
            Ok(out)
        }

        fn read_combined(&mut self, reg: u8, n: usize) -> io::Result<Vec<u8>> {
            let mut r = [reg];
            let mut out = vec![0u8; n];
            let mut msgs = [
                Msg {
                    addr: self.addr,
                    flags: 0,
                    len: 1,
                    buf: r.as_mut_ptr(),
                },
                Msg {
                    addr: self.addr,
                    flags: I2C_M_RD,
                    len: n as u16,
                    buf: out.as_mut_ptr(),
                },
            ];
            let mut data = RdwrData {
                msgs: msgs.as_mut_ptr(),
                nmsgs: 2,
            };
            // SAFETY: the messages point at live buffers of the stated lengths for the
            // duration of the call.
            let rc = unsafe { libc::ioctl(self.f.as_raw_fd(), I2C_RDWR as _, &mut data) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(out)
        }

        /// One sample in g.
        pub fn sample(&mut self) -> io::Result<[f64; 3]> {
            let b = self.read(super::REG_XOUT_EX_L, 6)?;
            let raw: [u8; 6] = b.try_into().map_err(|_| io::Error::other("short read"))?;
            Ok(self.cfg.sample(&raw))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_registers_decode() {
        let c = ChipConfig::decode(0xc1, 0x00, 0x04).unwrap();
        assert_eq!(c.range_g, 2.0);
        assert_eq!(c.bits, 12);
        assert_eq!(c.rate_hz, 32.0);
        assert!(c.wake);
        assert_eq!(c.lsb_per_g(), 1024.0);
        assert!(product_ok(0x10));
        assert!(!product_ok(0x11));
        assert!(ChipConfig::decode(0xc1, 0x0b, 0x04).is_none());
        assert!(ChipConfig::decode(0xc1, 0x00, 0x07).is_none());
        assert!(!ChipConfig::decode(0xc0, 0x00, 0x04).unwrap().wake);
    }

    #[test]
    fn samples_are_sign_extended() {
        let c = ChipConfig::decode(0xc1, 0x00, 0x04).unwrap();
        // X = +1024 (1 g), Y = -512 (-0.5 g), Z = -2048 (-2 g, full scale).
        let raw = [0x00, 0x04, 0x00, 0xfe, 0x00, 0xf8];
        assert_eq!(c.sample(&raw), [1.0, -0.5, -2.0]);
    }

    /// The camera tilted: gravity mostly on Z, some on X. Forward is +Y in chip axes.
    #[test]
    fn learns_gravity_then_the_forward_axis() {
        let tilt = 10f64.to_radians();
        let up = [tilt.sin(), 0.0, tilt.cos()];
        let mut m = Model::new(true);
        assert_eq!(m.state(), AccelState::Calibrating);
        for i in 0..GRAVITY_SAMPLES {
            let n = if i % 2 == 0 { 0.004 } else { -0.004 };
            m.on_sample([up[0] + n, up[1], up[2] - n], true);
        }
        assert_eq!(m.state(), AccelState::Ready);
        assert!(m.long_lat(up).is_none(), "axis not learned yet");
        // Accelerating and braking along +Y, with a little sideways noise.
        for i in 0..40 {
            let g = if i % 2 == 0 { 0.3 } else { -0.4 };
            let side = if i % 3 == 0 { 0.02 } else { -0.01 };
            let a = [up[0] + side, up[1] + g, up[2]];
            let h = m.horizontal(a).unwrap();
            m.learn(h, g, 15.0);
        }
        assert!(m.axis_learned());
        let (lon, lat) = m.long_lat([up[0], up[1] - 0.8, up[2]]).unwrap();
        assert!((lon + 0.8).abs() < 0.02, "{lon}");
        assert!(lat.abs() < 0.05, "{lat}");
    }

    #[test]
    fn a_moving_window_does_not_calibrate() {
        let mut m = Model::new(true);
        for i in 0..GRAVITY_SAMPLES {
            m.on_sample([0.0, (i as f64) * 0.01, 1.0], true);
        }
        assert_eq!(m.state(), AccelState::Calibrating);
        assert_eq!(Model::new(false).state(), AccelState::Absent);
    }

    #[test]
    fn gps_derivative() {
        assert!((gps_g(10.0, 10.980665, 0.1).unwrap() - 1.0).abs() < 1e-9);
        assert!(gps_g(1.0, 2.0, 0.0).is_none());
    }
}
