//! Front picture tuning through the MI ISP API, applied live.
//!
//! The IQ file loaded at start ([`super::pipeline::load_iq`]) fills the ISP's tables. Each
//! table the camera reports (sizes measured on the device, README "SigmaStar integration")
//! has the same shape: `u32 enable`, `u32 op_type` (0 = auto, 1 = manual), then 17
//! parameter sets of one size: the manual set and 16 auto sets, one per gain step, which the
//! ISP picks from as the light changes.
//!
//! recorderd keeps the ISP in auto and scales the strength fields of all 17 sets from the
//! IQ file's own values (read once, after the IQ load, and kept as the pristine copy), so a
//! "sharper" picture is still the stock tuning's shape across gain, just stronger. 50 means
//! the IQ file unchanged; 0 is ×0 and 100 is ×2.
//!
//! Which bytes are strengths was read from the camera's tables (they fall as gain rises):
//! saturation byte 0 of each 24-byte set; sharpness bytes 0 and 1 of each 74-byte set. The
//! sharpness bytes are confirmed on the camera; saturation stays provisional until the A/B
//! harness confirms it (README, "Picture tuning").
//! Brightness and contrast are single values (0–100, 50 neutral) and use manual mode.

use std::ffi::c_void;
use std::io;

use super::api::{Api, check};
use super::types::IspExpoLimit;
use crate::hal::{AntiFlicker, PictureTuning};

/// ISP channel of the front camera.
const CH: u32 = 0;

/// Table sizes (bytes) measured on the camera.
const SATURATION_SIZE: usize = 416;
const SATURATION_SET: usize = 24;
const SHARPNESS_SIZE: usize = 1268;
const SHARPNESS_SET: usize = 74;
const LEVEL_SIZE: usize = 76;

/// The IQ file's values, read once after the IQ load.
#[derive(Clone)]
pub struct Pristine {
    saturation: Vec<u8>,
    sharpness: Vec<u8>,
    brightness: Vec<u8>,
    contrast: Vec<u8>,
    expo: IspExpoLimit,
}

type Getter = unsafe extern "C" fn(u32, *mut c_void) -> i32;
type Setter = unsafe extern "C" fn(u32, *const c_void) -> i32;

fn read(name: &str, f: Getter, size: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; size];
    // SAFETY: the getter writes at most `size` bytes (measured with sentinel buffers).
    check(name, unsafe { f(CH, b.as_mut_ptr().cast()) })?;
    Ok(b)
}

fn write(name: &str, f: Setter, b: &[u8]) -> io::Result<()> {
    // SAFETY: a buffer of the size the library uses for this table.
    check(name, unsafe { f(CH, b.as_ptr().cast()) })
}

impl Pristine {
    /// The tables as hex, for the record (`ab-test` writes them next to the clips, so the
    /// strength fields can be checked against the full 17 sets).
    pub fn dump(&self) -> serde_json::Value {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        serde_json::json!({
            "saturation": hex(&self.saturation),
            "sharpness": hex(&self.sharpness),
            "brightness": hex(&self.brightness),
            "contrast": hex(&self.contrast),
            "expo_limit": format!("{:?}", self.expo),
        })
    }
}

/// Reads the IQ file's tables (call after the IQ load).
pub fn read_pristine(a: &Api) -> io::Result<Pristine> {
    let mut expo: IspExpoLimit = IspExpoLimit::default();
    // SAFETY: getter with a valid out pointer of the measured size.
    check("MI_ISP_AE_GetExposureLimit", unsafe {
        (a.MI_ISP_AE_GetExposureLimit)(CH, &mut expo)
    })?;
    Ok(Pristine {
        saturation: read(
            "MI_ISP_IQ_GetSaturation",
            a.MI_ISP_IQ_GetSaturation,
            SATURATION_SIZE,
        )?,
        sharpness: read(
            "MI_ISP_IQ_GetSharpness",
            a.MI_ISP_IQ_GetSharpness,
            SHARPNESS_SIZE,
        )?,
        brightness: read(
            "MI_ISP_IQ_GetBrightness",
            a.MI_ISP_IQ_GetBrightness,
            LEVEL_SIZE,
        )?,
        contrast: read("MI_ISP_IQ_GetContrast", a.MI_ISP_IQ_GetContrast, LEVEL_SIZE)?,
        expo,
    })
}

/// Scales the bytes at `offsets` of every parameter set of `table` by `value / 50`, clamped
/// to `max`. `table` is `enable, op_type, sets...`.
pub fn scale_sets(table: &[u8], set: usize, offsets: &[usize], value: u8, max: u8) -> Vec<u8> {
    let mut out = table.to_vec();
    if value == 50 {
        return out;
    }
    let f = f32::from(value.min(100)) / 50.0;
    let mut at = 8;
    while at + set <= out.len() {
        for &o in offsets {
            let v = (f32::from(out[at + o]) * f).round();
            out[at + o] = v.clamp(0.0, f32::from(max)) as u8;
        }
        at += set;
    }
    out
}

/// A single-value table (brightness, contrast) set to manual `value`, or the IQ file's own
/// when `value` is 50.
pub fn level(pristine: &[u8], value: u8) -> Vec<u8> {
    let mut out = pristine.to_vec();
    if value != 50 && out.len() >= 12 {
        out[0..4].copy_from_slice(&1u32.to_le_bytes());
        out[4..8].copy_from_slice(&1u32.to_le_bytes());
        out[8..12].copy_from_slice(&u32::from(value.min(100)).to_le_bytes());
    }
    out
}

/// The exposure limits for `t`, from the IQ file's.
pub fn expo_limit(p: &IspExpoLimit, t: &PictureTuning) -> IspExpoLimit {
    let mut e = *p;
    if t.ae_max_shutter_us != 0 {
        e.max_shutter_us = t.ae_max_shutter_us.max(e.min_shutter_us);
    }
    if t.ae_max_gain_x1024 != 0 {
        // Sensor gain first (IMX415: up to about ×32 analogue+digital in the sensor), the
        // rest in the ISP.
        let total = t.ae_max_gain_x1024.max(1024);
        let sensor = total.min(32 * 1024).max(e.min_sensor_gain);
        e.max_sensor_gain = sensor;
        e.max_isp_gain = (u64::from(total) * 1024 / u64::from(sensor)).max(1024) as u32;
    }
    e
}

/// `MI_ISP_AE_SetFlicker` value. Provisional (README, "Picture tuning"): the camera reads 0
/// with anti-flicker off; 1 = 60 Hz and 2 = 50 Hz is the SigmaStar order as far as known.
fn flicker_code(f: AntiFlicker) -> u32 {
    match f {
        AntiFlicker::Off => 0,
        AntiFlicker::Hz60 => 1,
        AntiFlicker::Hz50 => 2,
    }
}

/// Applies `t`. Returns the items that failed as `(setting id, reason)`.
pub fn apply(a: &Api, p: &Pristine, t: &PictureTuning) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    let mut note = |id: &str, r: io::Result<()>| {
        if let Err(e) = r {
            failed.push((id.to_owned(), e.to_string()));
        }
    };
    note(
        "sharpness",
        write(
            "MI_ISP_IQ_SetSharpness",
            a.MI_ISP_IQ_SetSharpness,
            &scale_sets(&p.sharpness, SHARPNESS_SET, &[0, 1], t.sharpness, 0x7f),
        ),
    );
    note(
        "saturation",
        write(
            "MI_ISP_IQ_SetSaturation",
            a.MI_ISP_IQ_SetSaturation,
            &scale_sets(&p.saturation, SATURATION_SET, &[0], t.saturation, 0x7f),
        ),
    );
    note(
        "brightness",
        write(
            "MI_ISP_IQ_SetBrightness",
            a.MI_ISP_IQ_SetBrightness,
            &level(&p.brightness, t.brightness),
        ),
    );
    note(
        "contrast",
        write(
            "MI_ISP_IQ_SetContrast",
            a.MI_ISP_IQ_SetContrast,
            &level(&p.contrast, t.contrast),
        ),
    );
    let ev: [i32; 2] = [i32::from(t.ev_comp_thirds), 3];
    // SAFETY: the 8-byte EV structure (EV, steps per EV) measured on the camera.
    note(
        "ev_comp",
        check("MI_ISP_AE_SetEVComp", unsafe {
            (a.MI_ISP_AE_SetEVComp)(CH, ev.as_ptr().cast())
        }),
    );
    let fl = flicker_code(t.anti_flicker);
    // SAFETY: a u32, as measured.
    note(
        "anti_flicker",
        check("MI_ISP_AE_SetFlicker", unsafe {
            (a.MI_ISP_AE_SetFlicker)(CH, &fl)
        }),
    );
    let e = expo_limit(&p.expo, t);
    // SAFETY: the 32-byte structure, read back from the library and edited.
    note(
        "ae_max_shutter_us",
        check("MI_ISP_AE_SetExposureLimit", unsafe {
            (a.MI_ISP_AE_SetExposureLimit)(CH, &e)
        }),
    );
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_keeps_header_and_clamps() {
        let mut t = vec![1, 0, 0, 0, 0, 0, 0, 0];
        t.extend([40, 9, 100, 7]);
        t.extend([20, 9, 30, 7]);
        assert_eq!(scale_sets(&t, 4, &[0, 2], 50, 0x7f), t);
        let s = scale_sets(&t, 4, &[0, 2], 100, 0x7f);
        assert_eq!(&s[..8], &t[..8]);
        assert_eq!(&s[8..], &[80, 9, 127, 7, 40, 9, 60, 7]);
        let z = scale_sets(&t, 4, &[0], 0, 0x7f);
        assert_eq!(z[8], 0);
        assert_eq!(z[12], 0);
    }

    #[test]
    fn level_is_manual_unless_neutral() {
        let p = vec![0u8; 76];
        assert_eq!(level(&p, 50), p);
        let l = level(&p, 70);
        assert_eq!(&l[..12], &[1, 0, 0, 0, 1, 0, 0, 0, 70, 0, 0, 0]);
    }

    #[test]
    fn exposure_limits() {
        let p = IspExpoLimit {
            min_shutter_us: 300,
            max_shutter_us: 14_000,
            min_fno_x10: 18,
            max_fno_x10: 18,
            min_sensor_gain: 1024,
            min_isp_gain: 1024,
            max_sensor_gain: 8192,
            max_isp_gain: 1024,
        };
        let t = PictureTuning {
            sharpness: 50,
            saturation: 50,
            contrast: 50,
            brightness: 50,
            denoise_temporal: 50,
            ev_comp_thirds: 0,
            anti_flicker: AntiFlicker::Off,
            ae_max_shutter_us: 0,
            ae_max_gain_x1024: 0,
        };
        let same = expo_limit(&p, &t);
        assert_eq!(same.max_shutter_us, 14_000);
        assert_eq!(same.max_sensor_gain, 8192);
        let night = expo_limit(
            &p,
            &PictureTuning {
                ae_max_shutter_us: 16_667,
                ae_max_gain_x1024: 64 * 1024,
                ..t
            },
        );
        assert_eq!(night.max_shutter_us, 16_667);
        assert_eq!(night.max_sensor_gain, 32 * 1024);
        assert_eq!(night.max_isp_gain, 2048);
    }
}
