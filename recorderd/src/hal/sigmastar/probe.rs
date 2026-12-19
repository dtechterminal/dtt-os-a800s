//! `recorderd mi-probe`: a read-only check of the MI declarations against the camera.
//!
//! Run while `cardv` records. Only getters are called. Each one writes into a buffer filled
//! with a sentinel byte (twice, with two different sentinels), so the report shows how many
//! bytes the library really wrote (the structure size it uses) next to the size declared in
//! `types.rs`, and the decoded values, which can be compared with cardv's configuration in
//! `/proc/mi_modules/*`. Nothing is created, set, bound or started.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::path::Path;

use serde_json::{Value, json};

use super::api::{Api, api};
use super::types::{
    DivpChn, DivpPort, IspExpoLimit, SnrPad, SnrPlane, SnrRes, VencChn, VencJpegParam, VencStat,
    VifDev, VifPort, VpeChn, VpeParam, VpePort,
};

const BUF: usize = 2048;
const FILLS: [u8; 2] = [0xa5, 0x5a];

/// One getter call: return code, bytes written, the raw bytes and the buffer.
struct Got {
    ret: i32,
    written: usize,
    buf: Vec<u64>,
}

impl Got {
    fn bytes(&self) -> &[u8] {
        // SAFETY: a u64 buffer viewed as bytes, same length in bytes.
        unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), BUF) }
    }

    /// The buffer as `T` (read unaligned; `T` is plain old data).
    fn as_<T: Copy>(&self) -> T {
        // SAFETY: BUF >= size_of::<T>() for every T used here; T is a repr(C) POD type, any
        // bit pattern of its integer fields is valid (pointers are only printed).
        unsafe { std::ptr::read_unaligned(self.buf.as_ptr().cast::<T>()) }
    }

    fn report(&self, declared: usize) -> Value {
        let n = self.written.max(declared).min(256);
        json!({
            "ret": format!("{:#x}", self.ret as u32),
            "written": self.written,
            "declared": declared,
            "hex": hex(&self.bytes()[..n]),
        })
    }
}

fn hex(b: &[u8]) -> String {
    b.chunks(4)
        .map(|w| w.iter().map(|x| format!("{x:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Calls `f` with a sentinel-filled buffer, once per sentinel.
fn get(mut f: impl FnMut(*mut c_void) -> i32) -> Got {
    let mut written = 0;
    let mut ret = 0;
    let mut last = Vec::new();
    for fill in FILLS {
        let mut buf = vec![u64::from_ne_bytes([fill; 8]); BUF / 8];
        ret = f(buf.as_mut_ptr().cast());
        // SAFETY: as in `Got::bytes`.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), BUF) };
        let w = bytes.iter().rposition(|&b| b != fill).map_or(0, |i| i + 1);
        written = written.max(w);
        last = buf;
    }
    Got {
        ret,
        written,
        buf: last,
    }
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn snr(a: &Api) -> Value {
    let mut pads = Vec::new();
    for pad in 0..2u32 {
        let mut count = 0u32;
        // SAFETY: getter with a valid out pointer.
        let rc = unsafe { (a.MI_SNR_QueryResCount)(pad, &mut count) };
        let mut modes = Vec::new();
        for i in 0..count.min(16) as u8 {
            // SAFETY: getter writing at most the structure into a BUF-sized buffer.
            let g = get(|p| unsafe { (a.MI_SNR_GetRes)(pad, i, p.cast()) });
            let r: SnrRes = g.as_();
            let (crop, out) = (r.crop, r.output);
            let (max, min) = (r.max_fps, r.min_fps);
            modes.push(json!({
                "raw": g.report(size_of::<SnrRes>()),
                "crop": [crop.x, crop.y, crop.w, crop.h],
                "output": [out.w, out.h],
                "fps": [min, max],
                "desc": cstr(&{ r.desc }),
            }));
        }
        let mut cur_idx = 0u8;
        // SAFETY: getter; the index is written to `cur_idx`, the mode into the buffer.
        let cur = get(|p| unsafe { (a.MI_SNR_GetCurRes)(pad, &mut cur_idx, p.cast()) });
        // SAFETY: getter.
        let padg = get(|p| unsafe { (a.MI_SNR_GetPadInfo)(pad, p.cast()) });
        let pi: SnrPad = padg.as_();
        // SAFETY: getter.
        let plg = get(|p| unsafe { (a.MI_SNR_GetPlaneInfo)(pad, 0, p.cast()) });
        let pl: SnrPlane = plg.as_();
        let mut fps = 0u32;
        let (mut mirror, mut flip, mut plane_mode) = (0u8, 0u8, 0u8);
        // SAFETY: getters with valid out pointers.
        let (r1, r2, r3) = unsafe {
            (
                (a.MI_SNR_GetFps)(pad, &mut fps),
                (a.MI_SNR_GetOrien)(pad, &mut mirror, &mut flip),
                (a.MI_SNR_GetPlaneMode)(pad, &mut plane_mode),
            )
        };
        // SAFETY: reading the MIPI arm of the union as plain words.
        let mipi = unsafe { pi.attr.mipi };
        pads.push(json!({
            "pad": pad,
            "res_count": [format!("{rc:#x}"), count],
            "modes": modes,
            "cur": { "index": cur_idx, "raw": cur.report(size_of::<SnrRes>()) },
            "pad_info": {
                "raw": padg.report(size_of::<SnrPad>()),
                "planes": pi.planes, "intf": pi.intf, "hdr": pi.hdr,
                "mipi": [mipi.lanes, mipi.rgb_fmt, mipi.yuv_order, mipi.hsync_mode,
                         mipi.samp_delay, mipi.hw_hdr, mipi.virt_chn],
                "early_init": pi.early_init,
            },
            "plane": {
                "raw": plg.report(size_of::<SnrPlane>()),
                "name": cstr(&pl.name),
                "capt": [pl.capt.x, pl.capt.y, pl.capt.w, pl.capt.h],
                "bayer": pl.bayer, "precision": pl.precision, "hdr_src": pl.hdr_src,
                "shutter_us": pl.shutter_us, "gain": pl.sensor_gain, "pixfmt": pl.pixfmt,
                "vif_pixfmt": pl.pixel_format(),
            },
            "fps": [format!("{r1:#x}"), fps],
            "orien": [format!("{r2:#x}"), mirror, flip],
            "plane_mode": [format!("{r3:#x}"), plane_mode],
        }));
    }
    Value::Array(pads)
}

fn vif(a: &Api) -> Value {
    let mut out = Vec::new();
    for dev in [0u32, 2] {
        // SAFETY: getter.
        let g = get(|p| unsafe { (a.MI_VIF_GetDevAttr)(dev, p.cast()) });
        let d: VifDev = g.as_();
        out.push(json!({
            "dev": dev, "raw": g.report(size_of::<VifDev>()),
            "intf": d.intf, "work": d.work, "hdr": d.hdr, "edge": d.edge, "input": d.input,
        }));
    }
    for chn in [0u32, 8] {
        // SAFETY: getter.
        let g = get(|p| unsafe { (a.MI_VIF_GetChnPortAttr)(chn, 0, p.cast()) });
        let v: VifPort = g.as_();
        out.push(json!({
            "chn": chn, "raw": g.report(size_of::<VifPort>()),
            "capt": [v.capt.x, v.capt.y, v.capt.w, v.capt.h], "dest": [v.dest.w, v.dest.h],
            "field": v.field, "interlaced": v.interlaced, "pixfmt": v.pixfmt,
            "frate": v.frate, "frame_lines": v.frame_lines,
        }));
    }
    Value::Array(out)
}

fn vpe(a: &Api) -> Value {
    // SAFETY: getters.
    let c = get(|p| unsafe { (a.MI_VPE_GetChannelAttr)(0, p.cast()) });
    let ch: VpeChn = c.as_();
    // SAFETY: getter.
    let pg = get(|p| unsafe { (a.MI_VPE_GetChannelParam)(0, p.cast()) });
    let pa: VpeParam = pg.as_();
    let mut ports = Vec::new();
    for port in 0..4u32 {
        // SAFETY: getter.
        let g = get(|p| unsafe { (a.MI_VPE_GetPortMode)(0, port, p.cast()) });
        let m: VpePort = g.as_();
        ports.push(json!({
            "port": port, "raw": g.report(size_of::<VpePort>()),
            "size": [m.size.w, m.size.h], "mirror": m.mirror, "flip": m.flip,
            "pixfmt": m.pixfmt, "compress": m.compress,
        }));
    }
    json!({
        "chn": {
            "raw": c.report(size_of::<VpeChn>()),
            "capt": [ch.capt.w, ch.capt.h], "pixfmt": ch.pixfmt, "hdr": ch.hdr,
            "sensor": ch.sensor, "mode": format!("{:#x}", ch.mode), "ldc_on": ch.ldc_on,
            "chn_port_mode": ch.chn_port_mode,
        },
        "param": {
            "raw": pg.report(size_of::<VpeParam>()),
            "hdr": pa.hdr, "nr3d": pa.nr3d_level, "mirror": pa.mirror, "flip": pa.flip,
        },
        "ports": ports,
    })
}

fn divp(a: &Api) -> Value {
    let mut out = Vec::new();
    for chn in [0u32, 1, 4, 12] {
        // SAFETY: getters.
        let g = get(|p| unsafe { (a.MI_DIVP_GetChnAttr)(chn, p.cast()) });
        let c: DivpChn = g.as_();
        // SAFETY: getter.
        let og = get(|p| unsafe { (a.MI_DIVP_GetOutputPortAttr)(chn, p.cast()) });
        let o: DivpPort = og.as_();
        out.push(json!({
            "chn": chn,
            "attr": { "raw": g.report(size_of::<DivpChn>()), "max": [c.max_w, c.max_h],
                      "tnr": c.tnr, "di": c.di, "rotate": c.rotate,
                      "crop": [c.crop.x, c.crop.y, c.crop.w, c.crop.h],
                      "mirror": c.mirror, "flip": c.flip },
            "out": { "raw": og.report(size_of::<DivpPort>()), "compress": o.compress,
                     "pixfmt": o.pixfmt, "size": [o.w, o.h] },
        }));
    }
    Value::Array(out)
}

fn venc(a: &Api) -> Value {
    let mut out = Vec::new();
    for chn in [0u32, 1, 2, 8] {
        // SAFETY: getters.
        let g = get(|p| unsafe { (a.MI_VENC_GetChnAttr)(chn, p.cast()) });
        let c: VencChn = g.as_();
        let mut dev = u32::MAX;
        // SAFETY: getter.
        let rd = unsafe { (a.MI_VENC_GetChnDevid)(chn, &mut dev) };
        // SAFETY: getter.
        let rc = get(|p| unsafe { (a.MI_VENC_GetRcParam)(chn, p) });
        // SAFETY: getter.
        let q = get(|p| unsafe { (a.MI_VENC_Query)(chn, p.cast()) });
        let st: VencStat = q.as_();
        // SAFETY: reading the H.26x arm as plain words.
        let h = unsafe { c.attr.u.h26x };
        out.push(json!({
            "chn": chn,
            "attr": { "raw": g.report(size_of::<VencChn>()), "codec": c.attr.codec,
                      "max": [h.max_w, h.max_h], "buf": h.buf_size, "profile": h.profile,
                      "by_frame": h.by_frame, "size": [h.w, h.h], "b": h.b_frames,
                      "ref": h.ref_num, "rc_mode": c.rc.mode, "rc": c.rc.v },
            "devid": [format!("{rd:#x}"), dev],
            "rc_param": rc.report(0),
            "query": { "raw": q.report(size_of::<VencStat>()), "cur_packs": st.cur_packs,
                       "fps": [st.fps_num, st.fps_den], "bitrate": st.bitrate },
        }));
    }
    // SAFETY: getter.
    let j = get(|p| unsafe { (a.MI_VENC_GetJpegParam)(8, p.cast()) });
    let jp: VencJpegParam = j.as_();
    out.push(
        json!({ "jpeg8": { "raw": j.report(size_of::<VencJpegParam>()),
                                "quality": jp.quality, "mcu_per_ecs": jp.mcu_per_ecs } }),
    );
    Value::Array(out)
}

fn isp(a: &Api) -> Value {
    // SAFETY: getter.
    let el = get(|p| unsafe { (a.MI_ISP_AE_GetExposureLimit)(0, p.cast()) });
    let e: IspExpoLimit = el.as_();
    let mut v = json!({
        "expo_limit": { "raw": el.report(size_of::<IspExpoLimit>()),
                        "shutter_us": [e.min_shutter_us, e.max_shutter_us],
                        "sensor_gain": [e.min_sensor_gain, e.max_sensor_gain],
                        "isp_gain": [e.min_isp_gain, e.max_isp_gain] },
    });
    type Getter = unsafe extern "C" fn(u32, *mut c_void) -> i32;
    let flick = a.MI_ISP_AE_GetFlicker;
    let mode = a.MI_ISP_AE_GetExpoMode;
    let list: [(&str, Getter); 12] = [
        ("ev_comp", a.MI_ISP_AE_GetEVComp),
        // SAFETY (both casts): same ABI, an out pointer either way.
        ("flicker", unsafe {
            std::mem::transmute::<unsafe extern "C" fn(u32, *mut u32) -> i32, Getter>(flick)
        }),
        ("expo_mode", unsafe {
            std::mem::transmute::<unsafe extern "C" fn(u32, *mut u32) -> i32, Getter>(mode)
        }),
        ("awb", a.MI_ISP_AWB_GetAttr),
        ("brightness", a.MI_ISP_IQ_GetBrightness),
        ("contrast", a.MI_ISP_IQ_GetContrast),
        ("saturation", a.MI_ISP_IQ_GetSaturation),
        ("sharpness", a.MI_ISP_IQ_GetSharpness),
        ("lightness", a.MI_ISP_IQ_GetLightness),
        ("wdr", a.MI_ISP_IQ_GetWDR),
        ("nr3d", a.MI_ISP_IQ_GetNR3D),
        ("color_to_gray", a.MI_ISP_IQ_GetColorToGray),
    ];
    for (name, f) in list {
        // SAFETY: getter writing its structure into a BUF-sized buffer.
        let g = get(|p| unsafe { f(0, p) });
        v[name] = g.report(0);
    }
    v
}

fn ai(a: &Api) -> Value {
    // SAFETY: getter.
    let g = get(|p| unsafe { (a.MI_AI_GetPubAttr)(0, p) });
    json!({ "pub_attr": g.report(0) })
}

/// Runs every getter and returns the report. `sys_init` calls `MI_SYS_Init` first (normally
/// not needed for getters; cardv has initialised the system).
pub fn run(lib_dir: &Path, sys_init: bool) -> io::Result<Value> {
    let a = api(lib_dir)?;
    let init = if sys_init {
        // SAFETY: no arguments; registers this process with mi_sys.
        Some(format!("{:#x}", unsafe { (a.MI_SYS_Init)() } as u32))
    } else {
        None
    };
    // SAFETY: getter.
    let ver = get(|p| unsafe { (a.MI_SYS_GetVersion)(p) });
    Ok(json!({
        "lib_dir": lib_dir,
        "sys_init": init,
        "sys_version": { "raw": ver.report(0), "text": cstr(&ver.bytes()[..128]) },
        "snr": snr(a),
        "vif": vif(a),
        "vpe": vpe(a),
        "divp": divp(a),
        "venc": venc(a),
        "isp": isp(a),
        "ai": ai(a),
    }))
}
