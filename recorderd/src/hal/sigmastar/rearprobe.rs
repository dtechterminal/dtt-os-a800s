//! `recorderd rear-probe`: prints the rear presence signals every 500 ms, one JSON line each
//! (CAMERA-ISSUES R19, the car test of the rear detection).
//!
//! Read-only, like `mi-probe`: it runs beside the recorder (recorderd or cardv) and only reads.
//!
//! - `anadec`: `MI_SNR_GetAnadecSrcAttr(pad 1, plane 0)`, the return code, `status` (word 0:
//!   0 not ready, 1 no signal, 2 connected) and the words. This is what recorderd's presence
//!   thread and cardv's `vifDetectTask` read.
//! - `tp9950` (with `--i2c BUS[:ADDR]`, address 0x44 by default, the driver's 0x88 in 8-bit
//!   form): TP9950 registers 0x01 (status: bit 7 video loss, bits 6 and 5 locked) and 0xfe/0xff
//!   (chip id) through `/dev/i2c-BUS`, as combined write-pointer-then-read transfers (no
//!   register is written). `--i2c scan` tries buses 0–2 at 0x44 and 0x45 once and keeps the
//!   first that answers.
//! - `venc1`: `MI_VENC_Query` on the rear encoder: its bit rate and frame rate (a no-signal
//!   frame encodes to a few kbit/s, a picture to hundreds or more).
//! - `vif` (with `--vif`): the VIF device 2 and channel 8 rows of `/proc/mi_modules/mi_vif/
//!   mi_vif0` (interrupt and frame counters). Off by default: the dump is large.

use std::io::{self, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::api::api;
use super::pipeline;
use super::types::VencStat;

/// Options.
#[derive(Debug, Clone, Default)]
pub struct Opts {
    /// Stop after this long (`None`: until killed).
    pub seconds: Option<u64>,
    /// Poll interval.
    pub every_ms: u64,
    /// `Some((bus, addr))`, or `Some((u32::MAX, 0))` to scan.
    pub i2c: Option<(u32, u16)>,
    /// Include the VIF rows.
    pub vif: bool,
    /// Call `MI_SYS_Init` first (not needed while a recorder runs).
    pub sys_init: bool,
}

/// Parses `--i2c` values: `1`, `1:0x45`, `scan`.
pub fn parse_i2c(v: &str) -> Result<(u32, u16), String> {
    if v == "scan" {
        return Ok((u32::MAX, 0));
    }
    let (bus, addr) = match v.split_once(':') {
        Some((b, a)) => (b, Some(a)),
        None => (v, None),
    };
    let bus: u32 = bus.parse().map_err(|_| format!("bad bus {bus:?}"))?;
    let addr = match addr {
        None => 0x44,
        Some(a) => {
            let h = a.trim_start_matches("0x");
            u16::from_str_radix(h, 16).map_err(|_| format!("bad address {a:?}"))?
        }
    };
    if addr > 0x7f {
        return Err(format!("address {addr:#x}: 7-bit please (0x88 is 0x44)"));
    }
    Ok((bus, addr))
}

/// Decodes TP9950 register 0x01 the way the tp9950 driver does.
pub fn decode_reg01(v: u8) -> Value {
    let loss = v & 0x80 != 0;
    let locked = v & 0x60 == 0x60;
    json!({
        "reg01": format!("{v:#04x}"),
        "video_loss": loss,
        "locked": locked,
        // What `pCus_BT656_GetSrcAttr` would answer from this one read (it retries 1s).
        "driver_status": if loss { 1 } else if locked { 2 } else { 1 },
    })
}

/// The VIF rows for device 2 / channel 8 from a `mi_vif0` dump: each data row whose first
/// column is 2 under a header naming `IsrCnt` (device counters) or `OutCount` (port counters).
pub fn vif_rows(dump: &str) -> Value {
    let mut header = "";
    let mut out = serde_json::Map::new();
    for line in dump.lines() {
        let t = line.trim();
        if t.starts_with("Dev ") {
            header = if t.contains("IsrCnt") {
                "dev"
            } else if t.contains("OutCount") {
                "port"
            } else if t.contains("FrameDoneCnt") {
                "ring"
            } else {
                ""
            };
            if !header.is_empty() {
                out.insert(format!("{header}_cols"), json!(squash(t)));
            }
            continue;
        }
        if !header.is_empty() && t.split_whitespace().next() == Some("2") {
            out.insert(header.to_owned(), json!(squash(t)));
        }
    }
    Value::Object(out)
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(target_os = "linux")]
mod i2c {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;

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

    pub struct Bus(File);

    impl Bus {
        pub fn open(bus: u32) -> io::Result<Bus> {
            Ok(Bus(OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!("/dev/i2c-{bus}"))?))
        }

        /// One combined transfer: the register pointer, then one byte read (no write to any
        /// register; atomic against the sensor driver's own transfers).
        pub fn read(&self, addr: u16, reg: u8) -> io::Result<u8> {
            let mut r = [reg];
            let mut out = [0u8; 1];
            let mut msgs = [
                Msg {
                    addr,
                    flags: 0,
                    len: 1,
                    buf: r.as_mut_ptr(),
                },
                Msg {
                    addr,
                    flags: I2C_M_RD,
                    len: 1,
                    buf: out.as_mut_ptr(),
                },
            ];
            let mut data = RdwrData {
                msgs: msgs.as_mut_ptr(),
                nmsgs: 2,
            };
            // SAFETY: the messages point at live buffers of the stated lengths for the call.
            let rc = unsafe { libc::ioctl(self.0.as_raw_fd(), I2C_RDWR as _, &mut data) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(out[0])
        }
    }
}

#[cfg(target_os = "linux")]
fn tp9950_open(want: (u32, u16)) -> (Option<(i2c::Bus, u32, u16)>, Value) {
    let tries: Vec<(u32, u16)> = if want.0 == u32::MAX {
        (0..3).flat_map(|b| [(b, 0x44), (b, 0x45)]).collect()
    } else {
        vec![want]
    };
    let mut log = Vec::new();
    for (bus, addr) in tries {
        let r = i2c::Bus::open(bus).and_then(|b| {
            let id = [b.read(addr, 0xfe)?, b.read(addr, 0xff)?];
            Ok((b, id))
        });
        match r {
            Ok((b, id)) => {
                let found = json!({"bus": bus, "addr": format!("{addr:#04x}"),
                                   "id": format!("{:02x}{:02x}", id[0], id[1]), "tried": log});
                return (Some((b, bus, addr)), found);
            }
            Err(e) => log.push(json!(format!("i2c-{bus} {addr:#04x}: {e}"))),
        }
    }
    (None, json!({"found": false, "tried": log}))
}

/// Runs the probe, printing one JSON line per poll to stdout.
pub fn run(lib_dir: &Path, o: &Opts) -> io::Result<()> {
    let a = api(lib_dir)?;
    if o.sys_init {
        // SAFETY: no arguments; registers this process with mi_sys.
        let r = unsafe { (a.MI_SYS_Init)() };
        eprintln!("rear-probe: MI_SYS_Init = {:#x}", r as u32);
    }
    #[cfg(target_os = "linux")]
    let tp = o.i2c.map(|w| {
        let (bus, info) = tp9950_open(w);
        println!("{}", json!({"tp9950_open": info}));
        bus
    });
    let every = Duration::from_millis(o.every_ms.max(100));
    let t0 = Instant::now();
    let end = o.seconds.map(|s| t0 + Duration::from_secs(s));
    let mut out = io::stdout().lock();
    loop {
        let t = Instant::now();
        let (r, w) = pipeline::anadec(a);
        let mut line = json!({
            "t_ms": t0.elapsed().as_millis() as u64,
            "anadec": {
                "ret": format!("{:#x}", r as u32),
                "status": w[0],
                "words": w.iter().take(8).map(|x| format!("{x:08x}")).collect::<Vec<_>>(),
            },
        });
        let mut st = [0u8; 256];
        // SAFETY: getter into a buffer larger than the structure.
        let q = unsafe { (a.MI_VENC_Query)(pipeline::chn::REAR_MAIN, st.as_mut_ptr().cast()) };
        // SAFETY: VencStat is plain old data and the buffer is larger.
        let s: VencStat = unsafe { std::ptr::read_unaligned(st.as_ptr().cast()) };
        let (bitrate, fps_num, fps_den, cur_packs) = (s.bitrate, s.fps_num, s.fps_den, s.cur_packs);
        line["venc1"] = json!({
            "ret": format!("{:#x}", q as u32),
            "bitrate": bitrate,
            "fps": [fps_num, fps_den],
            "cur_packs": cur_packs,
        });
        #[cfg(target_os = "linux")]
        if let Some(Some((bus, _, addr))) = &tp {
            line["tp9950"] = match bus.read(*addr, 0x01) {
                Ok(v) => decode_reg01(v),
                Err(e) => json!({"error": e.to_string()}),
            };
        }
        if o.vif {
            line["vif"] = match std::fs::read_to_string("/proc/mi_modules/mi_vif/mi_vif0") {
                Ok(d) => vif_rows(&d),
                Err(e) => json!({"error": e.to_string()}),
            };
        }
        writeln!(out, "{line}")?;
        out.flush()?;
        if end.is_some_and(|e| Instant::now() >= e)
            || crate::sys::STOP.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        std::thread::sleep(every.saturating_sub(t.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i2c_option() {
        assert_eq!(parse_i2c("1"), Ok((1, 0x44)));
        assert_eq!(parse_i2c("2:0x45"), Ok((2, 0x45)));
        assert_eq!(parse_i2c("scan"), Ok((u32::MAX, 0)));
        assert!(parse_i2c("1:0x88").is_err());
        assert!(parse_i2c("x").is_err());
    }

    #[test]
    fn reg01_as_the_driver_reads_it() {
        assert_eq!(decode_reg01(0x80)["driver_status"], 1);
        assert_eq!(decode_reg01(0x7e)["driver_status"], 2);
        assert_eq!(decode_reg01(0x7e)["locked"], true);
        assert_eq!(decode_reg01(0x20)["driver_status"], 1);
        assert_eq!(decode_reg01(0xe0)["video_loss"], true);
    }

    #[test]
    fn vif_rows_of_device_2() {
        let dump = "\
  Dev  Intf       Work  Clk  Hdr  IsrCnt  AsyncCnt  EnqCnt  BarCnt  CheckCnt  DequCnt
    0  MIPI   RGB_REAL    2    0   11355     11334   11333   11333     22657    11332
    2  MIPI  RGB_FRAME    2    0    9459     18886    9446    9443     28324     9440

  Dev  Chn  pipe  Port       Cap_size  Dest_size  Sel  Scan       Fmt  Rate  LineCnt  Atom       MetaInfo  OutCount  FailCount  Fps
    0    0     0     0(0,0,3840,2160)(3840,2160)    3     0  GB_10BPP     0     2160     1              0      2c44          0   31
    2    0     1     0(0,0,1920,1070)(1920,1070)    3     0YUV422UYVY     0     1070     38000000000024e1      24e0          1   26
";
        let v = vif_rows(dump);
        assert!(
            v["dev"]
                .as_str()
                .unwrap()
                .starts_with("2 MIPI RGB_FRAME 2 0 9459")
        );
        assert!(v["port"].as_str().unwrap().ends_with("24e0 1 26"));
        assert!(v["dev_cols"].as_str().unwrap().contains("IsrCnt"));
    }
}
