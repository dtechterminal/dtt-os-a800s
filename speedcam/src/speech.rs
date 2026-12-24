//! What an announcement sounds like.
//!
//! With a speed-camera voice pack (`PUT /api/v1/speedcams/voice`), an announcement is a
//! sequence of clips joined with short gaps:
//! - early warning: the type ("Speed camera ahead"), the distance ("in four hundred and fifty
//!   metres"), and the limit when it is known and has a clip ("Speed limit sixty");
//! - callouts: one clip each ("Camera in two hundred metres").
//!
//! The pack may put the early warning's parts in another order (its header's `order`,
//! [`dtt_core::voicepack::Header::order`]): the Hindi pack says the distance first, "साढ़े चार
//! सौ मीटर आगे" "स्पीड कैमरा।" "स्पीड लिमिट साठ।".
//!
//! The pack's clips are IMA ADPCM; the stock recorder plays plain 16-bit PCM WAVs (its own
//! prompts are 16 kHz mono PCM, docs/CONTRACTS.md "Speed cameras"), so the sequence is decoded
//! and written as one PCM WAV.
//!
//! "Watch your speed" (after a callout, or alone) and the rest reminder have their own
//! clips. Packs made before them lack those: a chime stands in ([`stand_in`]).
//!
//! Without a pack the camera still alerts with a chime: two rising tones for the early
//! warning and the 200 and 100 m callouts, three quick high tones at 10 m.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

use dtt_core::speedcams::{CLIP_OVER_LIMIT, CLIP_REST, SPOKEN_LIMITS_KMH, VOICE_CLIPS};
use dtt_core::voicepack::{self, ORDER_PARTS, Pack};

use crate::engine::{Announcement, Callout};

/// Sample rate of everything played.
pub const RATE: u32 = 16_000;
/// Silence between joined clips.
pub const GAP_MS: u32 = 90;

/// The clip ids of an announcement, in the default order (type, distance, limit).
pub fn clips(a: &Announcement) -> Vec<String> {
    clips_in(a, &ORDER_PARTS)
}

/// The clip ids of an announcement, the early warning's parts in `order` (a permutation of
/// [`ORDER_PARTS`], checked when the pack was read). The limit is left out when it is unknown
/// or has no clip.
pub fn clips_in<S: AsRef<str>>(a: &Announcement, order: &[S]) -> Vec<String> {
    match a.callout {
        Callout::Early { distance_m } => order
            .iter()
            .filter_map(|part| match part.as_ref() {
                "type" => Some(a.kind.ahead_clip().to_string()),
                "distance" => Some(format!("sc_in_{distance_m}")),
                "limit" => a
                    .limit_kmh
                    .filter(|l| SPOKEN_LIMITS_KMH.contains(&u32::from(*l)))
                    .map(|l| format!("sc_limit_{l}")),
                _ => None,
            })
            .collect(),
        Callout::At(m) => {
            let mut v = vec![format!("sc_at_{m}")];
            if a.over {
                v.push(CLIP_OVER_LIMIT.into());
            }
            v
        }
        Callout::Over => vec![CLIP_OVER_LIMIT.into()],
    }
}

/// Where a pack's clips are read from.
#[derive(Debug)]
enum Clips {
    Memory(Vec<u8>),
    /// The checked file, held open: camweb replaces a pack by renaming a new file over it, so
    /// what is open never changes.
    File(File),
}

/// A checked speed-camera voice pack. Only its header stays in memory when it is opened from a
/// file ([`Voice::open`]): about 1.1 MB with the guidance clips, of which one sentence needs a
/// few tens of KB.
#[derive(Debug)]
pub struct Voice {
    clips: Clips,
    pack: Pack,
}

impl Voice {
    pub fn parse(bytes: Vec<u8>) -> Result<Voice, String> {
        let pack = voicepack::parse_with(&bytes, VOICE_CLIPS).map_err(|e| e.reason())?;
        Ok(Voice {
            clips: Clips::Memory(bytes),
            pack,
        })
    }

    /// Reads and checks the pack at `path` once, then keeps the file open and only its header
    /// in memory. `None`: there is no such file.
    pub fn open(path: &Path) -> Option<Result<Voice, String>> {
        let file = File::open(path).ok()?;
        let read = || {
            let len = file.metadata().map_err(|e| e.to_string())?.len() as usize;
            if len > voicepack::MAX_PACK_BYTES {
                return Err("too large".to_string());
            }
            let mut bytes = vec![0u8; len];
            file.read_exact_at(&mut bytes, 0)
                .map_err(|e| e.to_string())?;
            voicepack::parse_with(&bytes, VOICE_CLIPS).map_err(|e| e.reason())
        };
        Some(read().map(|pack| Voice {
            clips: Clips::File(file),
            pack,
        }))
    }

    /// The clip `id` as the pack has it (a WAV); `None` when it has none or cannot be read.
    fn clip(&self, id: &str) -> Option<Vec<u8>> {
        let i = self.pack.header.clips.iter().position(|c| c.id == id)?;
        let (off, len) = self.pack.spans[i];
        match &self.clips {
            Clips::Memory(b) => Some(b[off..off + len].to_vec()),
            Clips::File(f) => {
                let mut b = vec![0u8; len];
                f.read_exact_at(&mut b, off as u64).ok()?;
                Some(b)
            }
        }
    }

    pub fn id(&self) -> &str {
        &self.pack.id
    }

    /// The pack has the clip `id` (the guidance clips are optional).
    pub fn has(&self, id: &str) -> bool {
        self.pack.header.clips.iter().any(|c| c.id == id)
    }

    pub fn label(&self) -> &str {
        &self.pack.header.label
    }

    /// The clip ids of `a` in this pack's order.
    pub fn clips(&self, a: &Announcement) -> Vec<String> {
        clips_in(a, &self.pack.header.order())
    }

    /// Each clip's length, from the pack's header (no decoding), and the pack's order.
    pub fn times(&self) -> ClipTimes {
        ClipTimes {
            samples: self
                .pack
                .header
                .clips
                .iter()
                .map(|c| (c.id.clone(), c.samples))
                .collect(),
            order: self
                .pack
                .header
                .order()
                .into_iter()
                .map(String::from)
                .collect(),
        }
    }

    /// The joined PCM of `ids`; `None` when a clip is missing or damaged.
    pub fn render(&self, ids: &[String]) -> Option<Vec<i16>> {
        let gap = (RATE * GAP_MS / 1000) as usize;
        let mut out = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                out.extend(std::iter::repeat_n(0i16, gap));
            }
            match self.clip(id) {
                Some(wav) => out.extend(voicepack::decode_clip(&wav).ok()?),
                None => out.extend(stand_in(id)?),
            }
        }
        Some(out)
    }
}

/// Clip lengths in samples, by id: what [`Voice::render`] of a sequence will last; and the
/// pack's order, so the engine plans with the sequence that will be said.
#[derive(Debug, Clone, Default)]
pub struct ClipTimes {
    samples: std::collections::HashMap<String, u32>,
    order: Vec<String>,
}

impl ClipTimes {
    /// The clip ids of `a` in the pack's order ([`Voice::clips`]).
    pub fn clips(&self, a: &Announcement) -> Vec<String> {
        clips_in(a, &self.order)
    }

    /// The pack has every one of `ids`.
    pub fn has_all(&self, ids: &[String]) -> bool {
        ids.iter().all(|i| self.samples.contains_key(i))
    }

    /// How long `a` takes to say, gaps included, seconds.
    pub fn seconds_for(&self, a: &Announcement) -> f64 {
        self.seconds_of(&self.clips(a))
    }

    /// How long `ids` take to say, gaps included, seconds.
    pub fn seconds_of(&self, ids: &[String]) -> f64 {
        let samples: u64 = ids
            .iter()
            .filter_map(|id| match self.samples.get(id) {
                Some(&n) => Some(u64::from(n)),
                None => stand_in(id).map(|s| s.len() as u64),
            })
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

/// The chime for a clip the pack may lack (`dtt_core::speedcams::OPTIONAL_VOICE_CLIPS`).
pub fn stand_in(id: &str) -> Option<Vec<i16>> {
    match id {
        CLIP_OVER_LIMIT => Some(over_chime()),
        CLIP_REST => Some(rest_chime()),
        _ => None,
    }
}

/// Too fast: high, low, high, low.
fn over_chime() -> Vec<i16> {
    let mut v = Vec::new();
    for _ in 0..2 {
        tone(&mut v, 1480.0, 110, 0.7);
        tone(&mut v, 988.0, 110, 0.7);
    }
    v
}

/// Guidance without its clips (an older voice pack, or none): two soft rising tones, unlike a
/// camera alert. It says "look at the screen", not which way.
pub fn nav_chime() -> Vec<i16> {
    let mut v = Vec::new();
    tone(&mut v, 587.0, 160, 0.5);
    silence(&mut v, 40);
    tone(&mut v, 880.0, 220, 0.5);
    v
}

/// The rest reminder: three slow falling tones, unlike any camera alert.
pub fn rest_chime() -> Vec<i16> {
    let mut v = Vec::new();
    for hz in [784.0, 659.0, 523.0] {
        tone(&mut v, hz, 350, 0.6);
        silence(&mut v, 60);
    }
    v
}

/// What an announcement sounds like without a voice pack.
pub fn chime_for(a: &Announcement) -> Vec<i16> {
    let mut v = chime(a.callout);
    if a.over && a.callout != Callout::Over {
        silence(&mut v, GAP_MS);
        v.extend(over_chime());
    }
    v
}

/// The chime played when there is no voice pack.
pub fn chime(c: Callout) -> Vec<i16> {
    let mut v = Vec::new();
    match c {
        Callout::Over => return over_chime(),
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
            over: false,
        }
    }

    /// A pack from before the overspeed warning still says the callout; the chime stands in for
    /// the clip it lacks, and the planned length counts it. A pack with the clip says it.
    #[test]
    fn over_the_limit_with_and_without_its_clip() {
        let over = Announcement {
            over: true,
            ..ann(Callout::At(200), Kind::SpeedFixed, Some(60))
        };
        assert_eq!(clips(&over), ["sc_at_200", "sc_over_limit"]);
        let now = shipped("en");
        let required: Vec<(String, Vec<u8>)> = VOICE_CLIPS
            .iter()
            .map(|id| (id.to_string(), now.clip(id).unwrap()))
            .collect();
        let old =
            Voice::parse(voicepack::build_with("en", "T", "t", &required, VOICE_CLIPS).unwrap())
                .unwrap();
        let pcm = old.render(&old.clips(&over)).unwrap();
        assert!((old.times().seconds_for(&over) - seconds(&pcm)).abs() < 1e-9);
        let call = old.render(&["sc_at_200".into()]).unwrap();
        let gap = (RATE * GAP_MS / 1000) as usize;
        assert_eq!(pcm.len(), call.len() + gap + over_chime().len());
        assert!(old.render(&["sc_rest".into()]).is_some());

        let clip = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/clips/en/digit_3.wav"
        ))
        .unwrap();
        let all: Vec<(String, Vec<u8>)> = VOICE_CLIPS
            .iter()
            .chain(dtt_core::speedcams::OPTIONAL_VOICE_CLIPS)
            .map(|id| (id.to_string(), clip.clone()))
            .collect();
        let new = Voice::parse(voicepack::build_with("en", "T", "t", &all, VOICE_CLIPS).unwrap())
            .unwrap();
        let one = voicepack::decode_clip(&clip).unwrap().len();
        assert_eq!(new.render(&clips(&over)).unwrap().len(), 2 * one + gap);
        assert!(chime_for(&over).len() > chime(over.callout).len());
        assert!(seconds(&rest_chime()) < 1.5);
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

    /// A pack whose header puts the distance first (the Hindi pack) is said in that order:
    /// "साढ़े चार सौ मीटर आगे" "स्पीड कैमरा।" "स्पीड लिमिट साठ।". Callouts are one clip either way.
    #[test]
    fn a_pack_with_the_distance_first() {
        let clip = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/clips/en/digit_3.wav"
        ))
        .unwrap();
        let all: Vec<(String, Vec<u8>)> = VOICE_CLIPS
            .iter()
            .map(|id| (id.to_string(), clip.clone()))
            .collect();
        let order = ["distance", "type", "limit"];
        let pack =
            voicepack::build_ordered("hi", "T", "t", Some(&order), &all, VOICE_CLIPS).unwrap();
        let v = Voice::parse(pack).unwrap();
        let early = ann(
            Callout::Early { distance_m: 450 },
            Kind::SpeedFixed,
            Some(60),
        );
        assert_eq!(
            v.clips(&early),
            vec!["sc_in_450", "sc_ahead_speed", "sc_limit_60"]
        );
        // The engine plans with the same sequence.
        assert_eq!(v.times().clips(&early), v.clips(&early));
        assert_eq!(
            v.clips(&ann(
                Callout::Early { distance_m: 1000 },
                Kind::RedLight,
                Some(33)
            )),
            vec!["sc_in_1000", "sc_ahead_red_light"]
        );
        assert_eq!(
            v.clips(&ann(Callout::Early { distance_m: 250 }, Kind::Mobile, None)),
            vec!["sc_in_250", "sc_ahead_mobile"]
        );
        assert_eq!(
            v.clips(&ann(Callout::At(200), Kind::Mobile, Some(60))),
            vec!["sc_at_200"]
        );
        let one = voicepack::decode_clip(&clip).unwrap().len();
        let pcm = v.render(&v.clips(&early)).unwrap();
        assert_eq!(pcm.len(), 3 * one + 2 * (RATE * GAP_MS / 1000) as usize);
        // Any order of the three parts works; the same parts are said.
        assert_eq!(
            clips_in(&early, &["limit", "type", "distance"]),
            vec!["sc_limit_60", "sc_ahead_speed", "sc_in_450"]
        );
    }

    fn shipped(lang: &str) -> Voice {
        let path = format!(
            "{}/../voice/packs/speedcam-{lang}.dttvoice",
            env!("CARGO_MANIFEST_DIR")
        );
        Voice::parse(std::fs::read(path).unwrap()).unwrap()
    }

    /// A shipped pack's sentences are short enough for the timing the engine plans with.
    fn check_timing(v: &Voice) {
        let t = v.times();
        let typical = v.clips(&ann(
            Callout::Early { distance_m: 450 },
            Kind::SpeedFixed,
            Some(60),
        ));
        let s = t.seconds_of(&typical);
        // The engine starts a sentence as early as its real length needs. Persian is the longest.
        assert!((3.0..=6.0).contains(&s), "{} {s}", v.label());
        let mut worst: f64 = 0.0;
        for k in Kind::ALL {
            for d in dtt_core::speedcams::EARLY_DISTANCES_M {
                for l in SPOKEN_LIMITS_KMH {
                    let a = ann(Callout::Early { distance_m: d }, k, Some(l as u8));
                    worst = worst.max(t.seconds_for(&a));
                }
            }
        }
        assert!(worst < 7.0, "{worst}");
        // "Ten metres." is short: under a second.
        assert!(t.seconds_of(&["sc_at_10".to_string()]) < 1.0);
        assert!(v.render(&typical).is_some());
    }

    /// The English pack the app pushes (voice/packs/speedcam-en.dttvoice) is accepted, has no
    /// `order` (so firmware from before the field takes it too) and is said type first.
    #[test]
    fn the_shipped_english_pack() {
        let v = shipped("en");
        assert_eq!(v.pack.header.language, "en");
        assert_eq!(v.pack.header.order, None);
        let early = ann(
            Callout::Early { distance_m: 450 },
            Kind::SpeedFixed,
            Some(60),
        );
        assert_eq!(v.clips(&early), clips(&early));
        assert_eq!(v.clips(&early)[0], "sc_ahead_speed");
        check_timing(&v);
    }

    /// Every shipped pack is accepted, labelled in its own language, said in its order, quick
    /// enough for the engine, and has the warnings and the guidance clips.
    #[test]
    fn the_shipped_packs() {
        let early = ann(
            Callout::Early { distance_m: 450 },
            Kind::SpeedFixed,
            Some(60),
        );
        let type_first = ["sc_ahead_speed", "sc_in_450", "sc_limit_60"];
        let distance_first = ["sc_in_450", "sc_ahead_speed", "sc_limit_60"];
        for (lang, name, order) in [
            ("en", "English", type_first),
            ("hi", "हिन्दी", distance_first),
            ("es", "Español", type_first),
            ("pt", "Português", type_first),
            ("ru", "Русский", distance_first),
            ("tr", "Türkçe", distance_first),
            ("pl", "Polski", distance_first),
            ("fa", "فارسی", distance_first),
        ] {
            let v = shipped(lang);
            assert_eq!(v.pack.header.language, lang);
            assert!(
                v.label().starts_with(&format!("{name} · ")),
                "{}",
                v.label()
            );
            assert_eq!(v.clips(&early), order, "{lang}");
            check_timing(&v);
            for id in voicepack::GUIDANCE_CLIPS {
                assert!(v.render(&[id.to_string()]).is_some(), "{lang} {id}");
            }
        }
    }

    /// Opened from a file only the header stays in memory; the sound is the same, also after
    /// camweb renamed another pack over it.
    #[test]
    fn a_pack_opened_from_its_file() {
        let dir = std::env::temp_dir().join(format!("sc-voice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("voice.dttvoice");
        assert!(Voice::open(&path).is_none());
        std::fs::write(&path, b"DTTVOX01").unwrap();
        assert!(Voice::open(&path).unwrap().is_err());
        let src = format!(
            "{}/../voice/packs/speedcam-en.dttvoice",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::copy(src, &path).unwrap();
        let v = Voice::open(&path).unwrap().unwrap();
        let ids = ["sc_ahead_speed".to_string(), "sc_in_450".to_string()];
        let want = shipped("en").render(&ids).unwrap();
        assert_eq!(v.render(&ids).unwrap(), want);
        std::fs::write(dir.join("new"), b"another").unwrap();
        std::fs::rename(dir.join("new"), &path).unwrap();
        assert_eq!(v.render(&ids).unwrap(), want);
        assert!(v.render(&["nope".to_string()]).is_none());
        let _ = std::fs::remove_dir_all(&dir);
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
