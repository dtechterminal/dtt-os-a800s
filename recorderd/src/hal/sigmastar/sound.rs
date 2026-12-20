//! The speaker through MI_AO (RECORDERD-VALIDATION G3), as cardv sets it up (MI trace trace1,
//! `~/a800s-dtt-build/recorderd-hw/trace1/`): `MI_AO_InitDev(NULL)`, device 0 at 16 kHz,
//! 16-bit, mono, 6 frames of 1024 samples, one channel, enabled, channel 0 enabled and not
//! muted. cardv's `MI_AO_SetVolume(0, 0, -100, …)` is refused by the library (`0xa0052003`) and
//! the volume reads 0 dB, so recorderd leaves the hardware at 0 dB and scales the samples.
//!
//! The amplifier is GPIO 8 (cardv's `ApkSpeakerOn`: `cardv_gpio_set_val(8, on)` through
//! `/sys/class/gpio/gpio8/value`), on only while a clip plays, as cardv does around each sound.
//! In a recorder switch boot nothing exports it, so recorderd does.
//!
//! The frame given to `MI_AO_SendFrame` is the one `MI_AI_GetFrame` fills (divinus's i6
//! `MI_AUDIO_Frame_t`, confirmed on the camera by trace1's AI frames): bit width at 0, sound mode
//! at 4, the data pointers at 8, the timestamp at 72, the sequence at 80, the lengths at 84.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io;
use std::time::{Duration, Instant};

use super::api::{Api, check, mi_group};
use super::types::AiAttr;
use crate::hal::SoundOut;

mi_group! {
    /// The MI_AO functions (cardv's calls, trace1).
    struct AoApi {
        MI_AO_InitDev(*const c_void);
        MI_AO_DeInitDev();
        MI_AO_SetPubAttr(u32, *const AiAttr);
        MI_AO_Enable(u32);
        MI_AO_Disable(u32);
        MI_AO_EnableChn(u32, u32);
        MI_AO_DisableChn(u32, u32);
        MI_AO_SetMute(u32, u32, u32);
        MI_AO_SendFrame(u32, u32, *const c_void, i32);
    }
}

const DEV: u32 = 0;
const CHN: u32 = 0;
/// Samples per frame (cardv's value).
const SAMPLES: usize = 1024;
/// Frames the device buffers (cardv's value; 384 ms).
const FRAMES: u32 = 6;
/// The speaker amplifier's GPIO.
const AMP_GPIO: u32 = 8;
/// Silence sent ahead of a clip while the amplifier comes up, and kept after it.
const LEAD_SAMPLES: usize = 1024;
const TAIL: Duration = Duration::from_millis(120);
/// How long `MI_AO_SendFrame` may wait for room (ms).
const SEND_TIMEOUT_MS: i32 = 1000;
/// The frame structure, as words: far larger than the library's (148 bytes and a few more).
type Words = [u32; 64];

/// cardv's AO device attributes (the AI layout: rate, width, mode, sound, frames, samples,
/// codec channels, channels).
fn attr() -> AiAttr {
    AiAttr {
        rate: crate::speaker::RATE,
        bit_width: 0,
        intf: 0,
        sound: 0,
        frames: FRAMES,
        samples_per_frame: SAMPLES as u32,
        codec_chns: 0,
        chns: 1,
        i2s: [0; 3],
    }
}

/// Writes `v` to a GPIO's sysfs file, exporting the pin and making it an output first if
/// needed (cardv's `cardv_gpio_export`, `cardv_gpio_set_direction`).
fn gpio_set(pin: u32, on: bool) -> io::Result<()> {
    let dir = format!("/sys/class/gpio/gpio{pin}");
    if !std::path::Path::new(&dir).exists() {
        std::fs::write("/sys/class/gpio/export", pin.to_string())?;
    }
    let dir_file = format!("{dir}/direction");
    if std::fs::read_to_string(&dir_file).map(|s| s.trim() != "out")? {
        std::fs::write(&dir_file, "out")?;
    }
    std::fs::write(format!("{dir}/value"), if on { "1" } else { "0" })
}

/// Scales samples by `db` (at most 0), rounding to nearest.
pub fn scaled(pcm: &[i16], db: i32) -> Vec<i16> {
    if db >= 0 {
        return pcm.to_vec();
    }
    let g = 10f32.powf(db as f32 / 20.0);
    pcm.iter()
        .map(|&s| (f32::from(s) * g).round() as i16)
        .collect()
}

/// MI_AO device 0, channel 0, open for this process.
pub struct Ao {
    d: AoApi,
}

impl Ao {
    /// Opens the device in cardv's order. The amplifier stays off until a clip plays.
    pub fn open(a: &'static Api) -> io::Result<Self> {
        let d = AoApi::resolve(a)?;
        let at = attr();
        // SAFETY: valid structures; NULL is what cardv passes to MI_AO_InitDev; plain calls.
        unsafe {
            check("MI_AO_InitDev", (d.MI_AO_InitDev)(std::ptr::null()))?;
            let r = check("MI_AO_SetPubAttr", (d.MI_AO_SetPubAttr)(DEV, &at))
                .and_then(|()| check("MI_AO_Enable", (d.MI_AO_Enable)(DEV)))
                .and_then(|()| check("MI_AO_EnableChn", (d.MI_AO_EnableChn)(DEV, CHN)))
                .and_then(|()| check("MI_AO_SetMute", (d.MI_AO_SetMute)(DEV, CHN, 0)));
            if let Err(e) = r {
                (d.MI_AO_DisableChn)(DEV, CHN);
                (d.MI_AO_Disable)(DEV);
                (d.MI_AO_DeInitDev)();
                return Err(e);
            }
        }
        let _ = gpio_set(AMP_GPIO, false);
        Ok(Self { d })
    }

    /// Sends `pcm` frame by frame (the last one padded with silence).
    fn send(&mut self, pcm: &[i16]) -> io::Result<()> {
        let mut buf = [0i16; SAMPLES];
        for (seq, chunk) in pcm.chunks(SAMPLES).enumerate() {
            buf[..chunk.len()].copy_from_slice(chunk);
            buf[chunk.len()..].fill(0);
            let mut f: Words = [0; 64];
            f[2] = buf.as_ptr() as usize as u32; // addr[0]
            f[20] = seq as u32; // sequence (byte 80)
            f[21] = (SAMPLES * 2) as u32; // len[0] (byte 84)
            // SAFETY: `f` outlives the call and points at `buf`, which holds one frame; the
            // library copies the frame before returning.
            let r =
                unsafe { (self.d.MI_AO_SendFrame)(DEV, CHN, f.as_ptr().cast(), SEND_TIMEOUT_MS) };
            check("MI_AO_SendFrame", r)?;
        }
        Ok(())
    }
}

impl SoundOut for Ao {
    fn play(&mut self, pcm: &[i16], db: i32) -> io::Result<()> {
        if let Err(e) = gpio_set(AMP_GPIO, true) {
            eprintln!("recorderd: speaker amplifier (GPIO {AMP_GPIO}) on: {e}");
        }
        let mut all = vec![0i16; LEAD_SAMPLES];
        all.extend(scaled(pcm, db));
        let started = Instant::now();
        let r = self.send(&all);
        // The device still holds up to FRAMES frames: let them play out before the amplifier
        // goes off.
        let length =
            Duration::from_millis(all.len() as u64 * 1000 / u64::from(crate::speaker::RATE));
        if let Some(rest) = (length + TAIL).checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
        let _ = gpio_set(AMP_GPIO, false);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_follows_the_db() {
        assert_eq!(scaled(&[1000, -1000], 0), vec![1000, -1000]);
        assert_eq!(scaled(&[1000, -1000], -20), vec![100, -100]);
        assert_eq!(scaled(&[30000], -33)[0], 672); // 671.6
        assert_eq!(scaled(&[i16::MIN], 0)[0], i16::MIN);
    }

    #[test]
    fn the_attributes_are_cardvs() {
        // trace1: MI_AO_SetPubAttr(0, {16000, 0, 0, 0, 6, 1024, 0, 1, ...}).
        let a = attr();
        assert_eq!(
            [
                a.rate,
                a.bit_width,
                a.intf,
                a.sound,
                a.frames,
                a.samples_per_frame,
                a.codec_chns,
                a.chns
            ],
            [16000, 0, 0, 0, 6, 1024, 0, 1]
        );
    }
}
