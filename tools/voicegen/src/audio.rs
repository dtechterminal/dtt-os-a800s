//! WAV in, cleaned 16 kHz IMA ADPCM WAV out.
//!
//! Clean-up for a small camera speaker: a 120 Hz high-pass (the speaker can't reproduce
//! lower and it wastes amplifier headroom), silence trimmed to short pads, 5 ms fades,
//! and peak normalisation to -1 dBFS. IMA ADPCM is 4 bits a sample (4:1 against PCM),
//! decodes with a few adds per sample on the camera, and every WAV tool reads it.

pub const RATE: u32 = 16_000;
const BLOCK_ALIGN: usize = 256;
/// Samples in one mono IMA ADPCM block: the header sample plus two per data byte.
pub const SAMPLES_PER_BLOCK: usize = 1 + (BLOCK_ALIGN - 4) * 2;

const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX_ADJ: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Mono PCM samples and their rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub samples: Vec<i16>,
}

/// (chunk id, chunk body)
type Chunk<'a> = (&'a [u8], &'a [u8]);

fn chunks(data: &[u8]) -> Result<Vec<Chunk<'_>>, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut out = Vec::new();
    let mut p = 12;
    while p + 8 <= data.len() {
        let id = &data[p..p + 4];
        let len = u32::from_le_bytes(data[p + 4..p + 8].try_into().unwrap()) as usize;
        let start = p + 8;
        // Streamed WAVs (some TTS services) write 0 or 0xFFFFFFFF as the data length.
        let end = if id == b"data" && (len == 0 || start.saturating_add(len) > data.len()) {
            data.len()
        } else {
            start
                .checked_add(len)
                .filter(|e| *e <= data.len())
                .ok_or("chunk runs past the end")?
        };
        out.push((id, &data[start..end]));
        p = end + (end - start) % 2;
    }
    Ok(out)
}

/// Reads a 16-bit PCM WAV (mono, or stereo mixed down).
pub fn read_pcm_wav(data: &[u8]) -> Result<Pcm, String> {
    let cs = chunks(data)?;
    let fmt = cs
        .iter()
        .find(|(id, _)| *id == b"fmt ")
        .ok_or("no fmt chunk")?
        .1;
    let body = cs
        .iter()
        .find(|(id, _)| *id == b"data")
        .ok_or("no data chunk")?
        .1;
    if fmt.len() < 16 {
        return Err("fmt chunk too short".into());
    }
    let tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let channels = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
    let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
    if !(tag == 1 || tag == 0xFFFE) || bits != 16 || !(1..=2).contains(&channels) {
        return Err(format!(
            "want 16-bit PCM mono or stereo, got tag {tag:#x}, {bits} bits, {channels} ch"
        ));
    }
    let frame = 2 * channels;
    let samples = body
        .chunks_exact(frame)
        .map(|f| {
            let s: i32 = f
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b) as i32)
                .sum();
            (s / channels as i32) as i16
        })
        .collect();
    Ok(Pcm { rate, samples })
}

pub fn write_pcm_wav(p: &Pcm) -> Vec<u8> {
    let data_len = p.samples.len() * 2;
    let mut w = Vec::with_capacity(44 + data_len);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&p.rate.to_le_bytes());
    w.extend_from_slice(&(p.rate * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in &p.samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

/// Resamples by windowed-sinc interpolation (Kaiser-like Blackman window, 32 taps a side),
/// with the cut-off at the lower Nyquist so downsampling does not alias.
pub fn resample(p: &Pcm, to: u32) -> Pcm {
    if p.rate == to || p.samples.is_empty() {
        return Pcm {
            rate: to,
            samples: p.samples.clone(),
        };
    }
    let ratio = to as f64 / p.rate as f64;
    let cutoff = ratio.min(1.0) * 0.95;
    let half = 32.0 / cutoff;
    let n_out = ((p.samples.len() as f64) * ratio).round() as usize;
    let src: Vec<f64> = p.samples.iter().map(|&s| s as f64).collect();
    let samples = (0..n_out)
        .map(|i| {
            let t = i as f64 / ratio;
            let lo = (t - half).ceil().max(0.0) as usize;
            let hi = ((t + half).floor() as usize).min(src.len() - 1);
            let mut acc = 0.0;
            for (j, s) in src.iter().enumerate().take(hi + 1).skip(lo) {
                let x = j as f64 - t;
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
                };
                let w = 0.42
                    + 0.5 * (std::f64::consts::PI * x / half).cos()
                    + 0.08 * (2.0 * std::f64::consts::PI * x / half).cos();
                acc += s * sinc * w * if x == 0.0 { cutoff } else { 1.0 };
            }
            acc.round().clamp(-32768.0, 32767.0) as i16
        })
        .collect();
    Pcm { rate: to, samples }
}

/// Speaker clean-up: high-pass, trim, fades, peak to -1 dBFS. Returns None for a silent clip.
pub fn clean(p: &Pcm) -> Option<Pcm> {
    let rate = p.rate as f64;
    let mut x: Vec<f64> = p.samples.iter().map(|&s| s as f64 / 32768.0).collect();

    // RBJ biquad high-pass, Butterworth Q.
    let (f0, q) = (120.0, std::f64::consts::FRAC_1_SQRT_2);
    let w0 = 2.0 * std::f64::consts::PI * f0 / rate;
    let alpha = w0.sin() / (2.0 * q);
    let cw = w0.cos();
    let a0 = 1.0 + alpha;
    let (b0, b1, b2) = (
        (1.0 + cw) / 2.0 / a0,
        -(1.0 + cw) / a0,
        (1.0 + cw) / 2.0 / a0,
    );
    let (a1, a2) = (-2.0 * cw / a0, (1.0 - alpha) / a0);
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    for s in x.iter_mut() {
        let y = b0 * *s + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        (x2, x1, y2, y1) = (x1, *s, y1, y);
        *s = y;
    }

    // Trim: first and last 10 ms window above -45 dBFS RMS, keep 30 ms before and 80 ms after.
    let win = (rate * 0.010) as usize;
    let thresh = 10f64.powf(-45.0 / 20.0);
    let loud: Vec<bool> = x
        .chunks(win.max(1))
        .map(|c| (c.iter().map(|v| v * v).sum::<f64>() / c.len() as f64).sqrt() > thresh)
        .collect();
    let first = loud.iter().position(|&l| l)?;
    let last = loud.iter().rposition(|&l| l)?;
    let start = (first * win).saturating_sub((rate * 0.030) as usize);
    let end = ((last + 1) * win + (rate * 0.080) as usize).min(x.len());
    let mut y = x[start..end].to_vec();

    let fade = ((rate * 0.005) as usize).min(y.len() / 2);
    let n = y.len();
    for i in 0..fade {
        let g = i as f64 / fade as f64;
        y[i] *= g;
        y[n - 1 - i] *= g;
    }
    let peak = y.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if peak <= 0.0 {
        return None;
    }
    let gain = 10f64.powf(-1.0 / 20.0) / peak;
    Some(Pcm {
        rate: p.rate,
        samples: y
            .iter()
            .map(|v| (v * gain * 32767.0).round().clamp(-32768.0, 32767.0) as i16)
            .collect(),
    })
}

struct Ima {
    pred: i32,
    index: i32,
}

impl Ima {
    fn decode(&mut self, nib: u8) -> i16 {
        let step = STEPS[self.index as usize];
        let mut diff = step >> 3;
        if nib & 4 != 0 {
            diff += step;
        }
        if nib & 2 != 0 {
            diff += step >> 1;
        }
        if nib & 1 != 0 {
            diff += step >> 2;
        }
        self.pred = if nib & 8 != 0 {
            self.pred - diff
        } else {
            self.pred + diff
        }
        .clamp(-32768, 32767);
        self.index = (self.index + INDEX_ADJ[(nib & 7) as usize]).clamp(0, 88);
        self.pred as i16
    }

    fn encode(&mut self, s: i16) -> u8 {
        let step = STEPS[self.index as usize];
        let mut diff = s as i32 - self.pred;
        let mut nib = 0u8;
        if diff < 0 {
            nib = 8;
            diff = -diff;
        }
        let mut st = step;
        for bit in [4u8, 2, 1] {
            if diff >= st {
                nib |= bit;
                diff -= st;
            }
            st >>= 1;
        }
        // Track the decoder exactly, so encoder and decoder never drift apart.
        self.decode(nib);
        nib
    }
}

/// Encodes mono 16 kHz PCM as an IMA ADPCM WAV (format 0x0011, 256-byte blocks).
pub fn encode_ima_wav(p: &Pcm) -> Vec<u8> {
    let mut data = Vec::new();
    let mut index = 0;
    for block in p.samples.chunks(SAMPLES_PER_BLOCK) {
        let mut st = Ima {
            pred: block[0] as i32,
            index,
        };
        data.extend_from_slice(&block[0].to_le_bytes());
        data.push(index as u8);
        data.push(0);
        let rest: Vec<i16> = block[1..]
            .iter()
            .copied()
            .chain(std::iter::repeat(0))
            .take(SAMPLES_PER_BLOCK - 1)
            .collect();
        for pair in rest.as_chunks::<2>().0 {
            let lo = st.encode(pair[0]);
            let hi = st.encode(pair[1]);
            data.push(lo | (hi << 4));
        }
        index = st.index;
    }
    let mut w = Vec::with_capacity(60 + data.len());
    let riff_len = 4 + (8 + 20) + (8 + 4) + (8 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(riff_len as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&20u32.to_le_bytes());
    w.extend_from_slice(&0x0011u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&p.rate.to_le_bytes());
    let avg = (p.rate as usize * BLOCK_ALIGN).div_ceil(SAMPLES_PER_BLOCK) as u32;
    w.extend_from_slice(&avg.to_le_bytes());
    w.extend_from_slice(&(BLOCK_ALIGN as u16).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&(SAMPLES_PER_BLOCK as u16).to_le_bytes());
    w.extend_from_slice(b"fact");
    w.extend_from_slice(&4u32.to_le_bytes());
    w.extend_from_slice(&(p.samples.len() as u32).to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

/// Decodes an IMA ADPCM WAV written by [`encode_ima_wav`] (or any mono IMA WAV).
pub fn decode_ima_wav(data: &[u8]) -> Result<Pcm, String> {
    let cs = chunks(data)?;
    let fmt = cs
        .iter()
        .find(|(id, _)| *id == b"fmt ")
        .ok_or("no fmt chunk")?
        .1;
    if fmt.len() < 20
        || u16::from_le_bytes([fmt[0], fmt[1]]) != 0x11
        || u16::from_le_bytes([fmt[2], fmt[3]]) != 1
    {
        return Err("not mono IMA ADPCM".into());
    }
    let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
    let align = u16::from_le_bytes([fmt[12], fmt[13]]) as usize;
    let total = cs
        .iter()
        .find(|(id, _)| *id == b"fact")
        .map(|(_, b)| u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize);
    let body = cs
        .iter()
        .find(|(id, _)| *id == b"data")
        .ok_or("no data chunk")?
        .1;
    let mut out = Vec::new();
    for block in body.chunks(align) {
        if block.len() < 4 {
            break;
        }
        let first = i16::from_le_bytes([block[0], block[1]]);
        if block[2] > 88 {
            return Err("bad step index".into());
        }
        let mut st = Ima {
            pred: first as i32,
            index: block[2] as i32,
        };
        out.push(first);
        for b in &block[4..] {
            out.push(st.decode(b & 0x0f));
            out.push(st.decode(b >> 4));
        }
    }
    if let Some(n) = total {
        out.truncate(n);
    }
    Ok(Pcm { rate, samples: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, secs: f64, amp: f64) -> Pcm {
        let n = (rate as f64 * secs) as usize;
        Pcm {
            rate,
            samples: (0..n)
                .map(|i| {
                    (amp * 32767.0
                        * (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin())
                        as i16
                })
                .collect(),
        }
    }

    fn snr_db(a: &[i16], b: &[i16]) -> f64 {
        let sig: f64 = a.iter().map(|&s| (s as f64).powi(2)).sum();
        let err: f64 = a
            .iter()
            .zip(b)
            .map(|(&x, &y)| (x as f64 - y as f64).powi(2))
            .sum();
        10.0 * (sig / err.max(1.0)).log10()
    }

    #[test]
    fn adpcm_round_trip_keeps_speech_band_tone_clean() {
        let p = tone(RATE, 440.0, 1.3, 0.5);
        let wav = encode_ima_wav(&p);
        // 4 bits a sample plus block headers and the 60-byte header.
        assert!(wav.len() < p.samples.len() / 2 + p.samples.len() / SAMPLES_PER_BLOCK * 4 + 300);
        let back = decode_ima_wav(&wav).unwrap();
        assert_eq!(back.rate, RATE);
        assert_eq!(
            back.samples.len(),
            p.samples.len(),
            "fact chunk trims the padded last block"
        );
        assert!(
            snr_db(&p.samples, &back.samples) > 25.0,
            "{}",
            snr_db(&p.samples, &back.samples)
        );
    }

    #[test]
    fn adpcm_matches_ffmpeg_layout() {
        let wav = encode_ima_wav(&tone(RATE, 300.0, 0.1, 0.3));
        assert_eq!(&wav[20..22], &0x11u16.to_le_bytes());
        assert_eq!(u16::from_le_bytes([wav[32], wav[33]]), 256, "block align");
        assert_eq!(
            u16::from_le_bytes([wav[38], wav[39]]),
            SAMPLES_PER_BLOCK as u16
        );
        assert_eq!(SAMPLES_PER_BLOCK, 505);
    }

    #[test]
    fn clean_trims_silence_and_normalises() {
        let mut s = vec![0i16; 8000];
        s.extend(tone(RATE, 500.0, 0.5, 0.1).samples);
        s.extend(vec![0i16; 16000]);
        let c = clean(&Pcm {
            rate: RATE,
            samples: s,
        })
        .unwrap();
        let secs = c.samples.len() as f64 / RATE as f64;
        assert!((0.55..0.65).contains(&secs), "{secs}");
        let peak = c.samples.iter().map(|s| (*s as i32).abs()).max().unwrap();
        assert!((28_000..=29_300).contains(&peak), "{peak}");
        assert!(
            c.samples[0].abs() < 50 && c.samples.last().unwrap().abs() < 50,
            "fades"
        );
        assert!(
            clean(&Pcm {
                rate: RATE,
                samples: vec![0; 4000]
            })
            .is_none()
        );
    }

    #[test]
    fn highpass_removes_rumble() {
        let low = clean(&tone(RATE, 40.0, 0.5, 0.5)).unwrap();
        let mixed: Vec<i16> = tone(RATE, 40.0, 0.5, 0.4)
            .samples
            .iter()
            .zip(tone(RATE, 1000.0, 0.5, 0.05).samples)
            .map(|(a, b)| a + b)
            .collect();
        let m = clean(&Pcm {
            rate: RATE,
            samples: mixed,
        })
        .unwrap();
        // After the high-pass the 1 kHz tone dominates: zero crossings near 2000 a second.
        let zc = m
            .samples
            .windows(2)
            .filter(|w| (w[0] >= 0) != (w[1] >= 0))
            .count() as f64
            / (m.samples.len() as f64 / RATE as f64);
        assert!(zc > 1500.0, "{zc}");
        assert!(!low.samples.is_empty());
    }

    #[test]
    fn resample_24k_to_16k_keeps_tone_and_length() {
        let p = tone(24_000, 1000.0, 0.5, 0.5);
        let r = resample(&p, RATE);
        assert_eq!(r.samples.len(), 8000);
        let reference = tone(RATE, 1000.0, 0.5, 0.5);
        assert!(snr_db(&reference.samples[200..7800], &r.samples[200..7800]) > 30.0);
    }

    #[test]
    fn pcm_wav_round_trip_and_streamed_length() {
        let p = tone(RATE, 700.0, 0.2, 0.4);
        let mut w = write_pcm_wav(&p);
        assert_eq!(read_pcm_wav(&w).unwrap(), p);
        w[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read_pcm_wav(&w).unwrap(), p);
    }
}
