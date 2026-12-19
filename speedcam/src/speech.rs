//! What an announcement sounds like.
//!
//! With a speed-camera voice pack (`PUT /api/v1/speedcams/voice`), an announcement is a
//! sequence of clips joined with short gaps:
//! - early warning: the type ("Speed camera ahead"), the distance ("in four hundred and fifty
//!   metres"), and the limit when it is known and has a clip ("Speed limit sixty");
//! - callouts: one clip each ("Camera in two hundred metres").
//!
//! The pack's clips are IMA ADPCM; the stock recorder plays plain 16-bit PCM WAVs (its own
//! prompts are 16 kHz mono PCM, docs/CONTRACTS.md "Speed cameras"), so the sequence is decoded
//! and written as one PCM WAV.
//!
//! Without a pack the camera still alerts with a chime: two rising tones for the early
//! warning and the 200 and 100 m callouts, three quick high tones at 10 m.

use dtt_core::speedcams::{SPOKEN_LIMITS_KMH, VOICE_CLIPS};
use dtt_core::voicepack::{self, Pack};

use crate::engine::{Announcement, Callout};

/// Sample rate of everything played.
pub const RATE: u32 = 16_000;
/// Silence between joined clips.
pub const GAP_MS: u32 = 90;

/// The clip ids of an announcement.
pub fn clips(a: &Announcement) -> Vec<String> {
    match a.callout {
        Callout::Early { distance_m } => {
            let mut v = vec![
                a.kind.ahead_clip().to_string(),
                format!("sc_in_{distance_m}"),
            ];
            if let Some(l) = a.limit_kmh
                && SPOKEN_LIMITS_KMH.contains(&(l as u32))
            {
                v.push(format!("sc_limit_{l}"));
            }
            v
        }
        Callout::At(m) => vec![format!("sc_at_{m}")],
    }
}

/// A checked speed-camera voice pack, kept in memory (a few hundred KB).
#[derive(Debug, Clone)]
pub struct Voice {
    bytes: Vec<u8>,
    pack: Pack,
}

impl Voice {
    pub fn parse(bytes: Vec<u8>) -> Result<Voice, String> {
        let pack = voicepack::parse_with(&bytes, VOICE_CLIPS).map_err(|e| e.reason())?;
        Ok(Voice { bytes, pack })
    }

    pub fn id(&self) -> &str {
        &self.pack.id
    }

    pub fn label(&self) -> &str {
        &self.pack.header.label
    }

    /// Each clip's length, from the pack's header (no decoding).
    pub fn times(&self) -> ClipTimes {
        ClipTimes(
            self.pack
                .header
                .clips
                .iter()
                .map(|c| (c.id.clone(), c.samples))
                .collect(),
        )
    }

    /// The joined PCM of `ids`; `None` when a clip is missing or damaged.
    pub fn render(&self, ids: &[String]) -> Option<Vec<i16>> {
        let gap = (RATE * GAP_MS / 1000) as usize;
        let mut out = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let wav = self.pack.clip(&self.bytes, id)?;
            if i > 0 {
                out.extend(std::iter::repeat_n(0i16, gap));
            }
            out.extend(voicepack::decode_clip(wav).ok()?);
        }
        Some(out)
    }
}

/// Clip lengths in samples, by id: what [`Voice::render`] of a sequence will last.
#[derive(Debug, Clone, Default)]
pub struct ClipTimes(std::collections::HashMap<String, u32>);

impl ClipTimes {
    /// How long `ids` take to say, gaps included, seconds.
    pub fn seconds_of(&self, ids: &[String]) -> f64 {
        let samples: u64 = ids
            .iter()
            .filter_map(|id| self.0.get(id))
            .map(|&n| u64::from(n))
            .sum();
        let gaps = ids.len().saturating_sub(1) as u64 * u64::from(RATE * GAP_MS / 1000);
        (samples + gaps) as f64 / f64::from(RATE)
    }
}

fn tone(out: &mut Vec<i16>, hz: f64, ms: u32, amp: f64) {
    let n = (RATE * ms / 1000) as usize;
    let fade = (RATE as usize * 8 / 1000).min(n / 2);
    for i in 0..n {
        let env = if i < fade {
            i as f64 / fade as f64
        } else if i >= n - fade {
            (n - i) as f64 / fade as f64
        } else {
            1.0
        };
        let s = (2.0 * std::f64::consts::PI * hz * i as f64 / RATE as f64).sin();
        out.push((s * env * amp * 32767.0) as i16);
    }
}

fn silence(out: &mut Vec<i16>, ms: u32) {
    out.extend(std::iter::repeat_n(0i16, (RATE * ms / 1000) as usize));
}

/// The chime played when there is no voice pack.
pub fn chime(c: Callout) -> Vec<i16> {
    let mut v = Vec::new();
    match c {
        Callout::At(10) => {
            for _ in 0..3 {
                tone(&mut v, 1760.0, 90, 0.7);
                silence(&mut v, 60);
            }
        }
        _ => {
            tone(&mut v, 880.0, 160, 0.7);
            silence(&mut v, 40);
            tone(&mut v, 1320.0, 220, 0.7);
        }
    }
    v
}

/// A 16 kHz mono 16-bit PCM WAV, the format of the stock recorder's own prompts.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

/// Playing time of `samples`, seconds.
pub fn seconds(samples: &[i16]) -> f64 {
    samples.len() as f64 / RATE as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::speedcams::Kind;

    fn ann(callout: Callout, kind: Kind, limit: Option<u8>) -> Announcement {
        Announcement {
            cam: 0,
            callout,
            kind,
            limit_kmh: limit,
        }
    }

    #[test]
    fn sequences() {
        assert_eq!(
            clips(&ann(
                Callout::Early { distance_m: 450 },
                Kind::SpeedFixed,
                Some(60)
            )),
            vec!["sc_ahead_speed", "sc_in_450", "sc_limit_60"]
        );
        assert_eq!(
            clips(&ann(
                Callout::Early { distance_m: 1000 },
                Kind::RedLight,
                Some(33)
            )),
            vec!["sc_ahead_red_light", "sc_in_1000"]
        );
        assert_eq!(
            clips(&ann(Callout::At(10), Kind::Mobile, None)),
            vec!["sc_at_10"]
        );
        // Every sequence the engine can produce exists in the pack's required set.
        for k in Kind::ALL {
            for d in dtt_core::speedcams::EARLY_DISTANCES_M {
                for l in SPOKEN_LIMITS_KMH {
                    for id in clips(&ann(Callout::Early { distance_m: d }, k, Some(l as u8))) {
                        assert!(VOICE_CLIPS.contains(&id.as_str()), "{id}");
                    }
                }
            }
        }
    }

    #[test]
    fn render_joins_clips_and_wav_is_pcm() {
        let clip = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/clips/en/digit_3.wav"
        ))
        .unwrap();
        let one = voicepack::decode_clip(&clip).unwrap().len();
        let all: Vec<(String, Vec<u8>)> = VOICE_CLIPS
            .iter()
            .map(|id| (id.to_string(), clip.clone()))
            .collect();
        let pack = voicepack::build_with("en", "T", "t", &all, VOICE_CLIPS).unwrap();
        let v = Voice::parse(pack).unwrap();
        let ids = clips(&ann(
            Callout::Early { distance_m: 300 },
            Kind::Other,
            Some(50),
        ));
        let pcm = v.render(&ids).unwrap();
        assert_eq!(pcm.len(), 3 * one + 2 * (RATE * GAP_MS / 1000) as usize);
        assert!((v.times().seconds_of(&ids) - seconds(&pcm)).abs() < 1e-9);
        assert!(v.render(&["nope".to_string()]).is_none());
        let w = wav(&pcm);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([w[20], w[21]]), 1);
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 16_000);
        assert_eq!(w.len(), 44 + 2 * pcm.len());
        assert!(Voice::parse(b"DTTVOX01".to_vec()).is_err());
    }

    /// The pack the app pushes (voice/packs/speedcam-en.dttvoice) is accepted, and its
    /// sentences are short enough for the timing the engine plans with.
    #[test]
    fn the_shipped_english_pack() {
        let b = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/packs/speedcam-en.dttvoice"
        ))
        .unwrap();
        let v = Voice::parse(b).unwrap();
        let t = v.times();
        let typical = clips(&ann(
            Callout::Early { distance_m: 450 },
            Kind::SpeedFixed,
            Some(60),
        ));
        let s = t.seconds_of(&typical);
        assert!((3.0..=5.0).contains(&s), "{s}");
        let mut worst: f64 = 0.0;
        for k in Kind::ALL {
            for d in dtt_core::speedcams::EARLY_DISTANCES_M {
                for l in SPOKEN_LIMITS_KMH {
                    let ids = clips(&ann(Callout::Early { distance_m: d }, k, Some(l as u8)));
                    worst = worst.max(t.seconds_of(&ids));
                }
            }
        }
        assert!(worst < 7.0, "{worst}");
        // "Ten metres." is short: under a second.
        assert!(t.seconds_of(&["sc_at_10".to_string()]) < 1.0);
        assert!(v.render(&typical).is_some());
    }

    #[test]
    fn chimes() {
        let a = chime(Callout::At(200));
        let b = chime(Callout::At(10));
        assert!((0.3..0.6).contains(&seconds(&a)), "{}", seconds(&a));
        assert!((0.3..0.6).contains(&seconds(&b)));
        assert!(a.iter().any(|s| *s > 20_000));
        assert_ne!(a, b);
    }
}
