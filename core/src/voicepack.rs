//! Voice packs (UI-13): the camera's spoken prompts in one file, replaceable from the app.
//!
//! The camera ships with a built-in English pack. A paired phone can replace it with any pack
//! (`PUT /api/v1/voice/pack`, API §10.6) and put English back (`DELETE`). One format serves
//! the firmware's built-in pack, the packs the app carries, and `tools/voicegen`, which makes
//! them all.
//!
//! ```text
//! "DTTVOX01"                  8 bytes
//! header length               u32 little-endian, at most 64 KiB
//! header                      UTF-8 JSON, see [`Header`]
//! clips                       each clip's bytes, in header order, nothing after the last
//! ```
//!
//! A speed-camera pack may say in which order its early warning's parts are joined
//! ([`Header::order`]), so a language can put the distance first (Hindi: "साढ़े चार सौ मीटर
//! आगे" "स्पीड कैमरा।"). The field is left out when it is the default order, so a pack without
//! it is byte for byte what older tools made, and every older pack reads the same.
//!
//! A clip is a 16 kHz mono IMA ADPCM WAV (format 0x0011, 256-byte blocks, 505 samples a
//! block), at most [`MAX_CLIP_MS`] long. The pack's id is the SHA-256 of the whole file.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const MAGIC: &[u8; 8] = b"DTTVOX01";
pub const VERSION: u32 = 1;
/// 1.5 MiB: the camera keeps the active pack and, while installing, its `.tmp` copy on the
/// shared 6.2 MiB `dtt` UBI volume next to the service overrides (os/README.md "Flash
/// layout"). 43 English prompts are about 0.7 to 0.9 MiB at 16 kHz IMA ADPCM (8 KB/s).
pub const MAX_PACK_BYTES: usize = 1536 << 10;
pub const MAX_HEADER_BYTES: usize = 64 << 10;
pub const MAX_CLIPS: usize = 256;
pub const MAX_CLIP_MS: u32 = 15_000;
pub const SAMPLE_RATE: u32 = 16_000;
const BLOCK_ALIGN: u16 = 256;
const SAMPLES_PER_BLOCK: u16 = 505;
/// The parts of a speed-camera early warning (`speedcamd`'s sentence), in the default order:
/// what is ahead (`sc_ahead_<type>`), how far (`sc_in_<metres>`), the limit (`sc_limit_<km/h>`).
pub const ORDER_PARTS: [&str; 3] = ["type", "distance", "limit"];

/// Every clip a pack must have: the ids in `voice/catalog.toml` (voicegen's tests keep the two
/// equal). A pack may carry more, for newer firmware; the camera ignores ids it does not use.
pub const REQUIRED_CLIPS: &[&str] = &[
    "rec_started",
    "rec_stopped",
    "card_missing",
    "card_error",
    "card_slow",
    "card_full_locked",
    "card_formatted",
    "rear_lost",
    "rear_back",
    "heat_live_off",
    "heat_fps",
    "heat_shutdown",
    "power_low",
    "clip_saved",
    "event_locked",
    "photo_taken",
    "mic_on",
    "mic_off",
    "pair_request",
    "pair_press",
    "pair_done",
    "pair_denied",
    "phones_forgotten",
    "auth_attack",
    "update_done",
    "shutting_down",
    "parking_start",
    "parked_none",
    "parked_one",
    "parked_many_pre",
    "parked_many_post",
    "deter",
    "digit_0",
    "digit_1",
    "digit_2",
    "digit_3",
    "digit_4",
    "digit_5",
    "digit_6",
    "digit_7",
    "digit_8",
    "digit_9",
    "more_than_nine",
];

/// The clips a *driving pack* (the speed-camera pack, `voice/speedcam/catalog.toml`) has besides
/// [`crate::speedcams::VOICE_CLIPS`]: the overspeed and rest warnings and turn-by-turn guidance
/// (what each says and how they join: voice/README.md "Driving prompts"). The camera never
/// requires them, so firmware from before them takes the pack, and a pack from before them still
/// works: whoever speaks one asks [`Pack::clip`] first.
pub const DRIVING_EXTRA_CLIPS: &[&str] = &[
    "overspeed",
    "rest_reminder",
    "nav_in_50",
    "nav_in_100",
    "nav_in_150",
    "nav_in_200",
    "nav_in_250",
    "nav_in_300",
    "nav_in_400",
    "nav_in_500",
    "nav_in_600",
    "nav_in_700",
    "nav_in_800",
    "nav_in_900",
    "nav_in_1000",
    "nav_in_1500",
    "nav_in_2000",
    "nav_in_3000",
    "nav_in_5000",
    "nav_in_10000",
    "nav_left",
    "nav_right",
    "nav_slight_left",
    "nav_slight_right",
    "nav_sharp_left",
    "nav_sharp_right",
    "nav_keep_left",
    "nav_keep_right",
    "nav_exit",
    "nav_roundabout_1",
    "nav_roundabout_2",
    "nav_roundabout_3",
    "nav_roundabout_4",
    "nav_roundabout_5",
    "nav_roundabout_6",
    "nav_roundabout_7",
    "nav_roundabout_8",
    "nav_roundabout",
    "nav_uturn",
    "nav_continue",
    "nav_arriving",
    "nav_arrive",
    "nav_rerouted",
    "nav_then",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub v: u32,
    /// BCP 47 primary language: `en`, `hi`.
    pub language: String,
    /// What the app shows, e.g. `English · Simran`. At most 64 characters.
    pub label: String,
    /// Where the audio came from, e.g. `sarvam:bulbul:v4-flash:simran_en_customer:pace1`.
    pub source: String,
    /// Speed-camera packs only: the order of the early warning's parts, a permutation of
    /// [`ORDER_PARTS`]. Absent (and never written) for the default order. Firmware before this
    /// field refuses a pack that has it (`deny_unknown_fields`), so a pack only carries it when
    /// its language needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<String>>,
    pub clips: Vec<ClipEntry>,
}

impl Header {
    /// The early warning's parts in this pack's order ([`ORDER_PARTS`] when it has none).
    pub fn order(&self) -> Vec<&str> {
        match &self.order {
            Some(o) => o.iter().map(String::as_str).collect(),
            None => ORDER_PARTS.to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipEntry {
    pub id: String,
    pub len: u32,
    pub sha256: String,
    /// Decoded length, from the WAV's `fact` chunk.
    pub samples: u32,
}

/// A checked pack: its header, where each clip sits in the file, and its id.
#[derive(Debug, Clone, PartialEq)]
pub struct Pack {
    pub header: Header,
    /// `(offset, len)` of each clip in the file, in header order.
    pub spans: Vec<(usize, usize)>,
    /// SHA-256 of the whole file, lowercase hex.
    pub id: String,
}

impl Pack {
    pub fn clip<'a>(&self, file: &'a [u8], id: &str) -> Option<&'a [u8]> {
        let i = self.header.clips.iter().position(|c| c.id == id)?;
        let (o, l) = self.spans[i];
        file.get(o..o + l)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackError {
    TooLarge,
    BadMagic,
    BadHeader(String),
    MissingClip(String),
    BadClip { id: String, reason: String },
    TrailingBytes,
}

impl PackError {
    /// The `details.reason` the API returns with `bad_voice_pack`.
    pub fn reason(&self) -> String {
        match self {
            PackError::TooLarge => format!("larger than {MAX_PACK_BYTES} bytes"),
            PackError::BadMagic => "not a DTTVOX01 voice pack".into(),
            PackError::BadHeader(m) => format!("header: {m}"),
            PackError::MissingClip(id) => format!("clip {id} missing"),
            PackError::BadClip { id, reason } => format!("clip {id}: {reason}"),
            PackError::TrailingBytes => "bytes after the last clip".into(),
        }
    }
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason())
    }
}

impl std::error::Error for PackError {}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Checks one clip is a 16 kHz mono IMA ADPCM WAV of sensible length; returns its sample count.
pub fn check_clip(wav: &[u8]) -> Result<u32, String> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let (mut fmt, mut fact, mut data) = (None, None, None);
    let mut p = 12usize;
    while p + 8 <= wav.len() {
        let id = &wav[p..p + 4];
        let len = u32::from_le_bytes(wav[p + 4..p + 8].try_into().unwrap()) as usize;
        let body = wav
            .get(p + 8..p + 8 + len)
            .ok_or("chunk runs past the end")?;
        match id {
            b"fmt " => fmt = Some(body),
            b"fact" => fact = Some(body),
            // One only: what is checked here has to be what decode_clip plays.
            b"data" if data.is_some() => return Err("more than one data chunk".into()),
            b"data" => data = Some(body),
            _ => {}
        }
        p += 8 + len + len % 2;
    }
    let fmt = fmt.ok_or("no fmt chunk")?;
    let data = data.ok_or("no data chunk")?;
    let fact = fact.filter(|f| f.len() >= 4).ok_or("no fact chunk")?;
    let u16at = |i: usize| u16::from_le_bytes([fmt[i], fmt[i + 1]]);
    if fmt.len() < 20
        || u16at(0) != 0x0011
        || u16at(2) != 1
        || u32::from_le_bytes(fmt[4..8].try_into().unwrap()) != SAMPLE_RATE
        || u16at(12) != BLOCK_ALIGN
        || u16at(14) != 4
        || u16at(18) != SAMPLES_PER_BLOCK
    {
        return Err("not 16 kHz mono IMA ADPCM with 256-byte blocks".into());
    }
    let samples = u32::from_le_bytes(fact[0..4].try_into().unwrap());
    let blocks = data.len().div_ceil(BLOCK_ALIGN as usize) as u64;
    if samples == 0 || samples as u64 > blocks * SAMPLES_PER_BLOCK as u64 {
        return Err("sample count does not match the data".into());
    }
    if samples as u64 * 1000 > MAX_CLIP_MS as u64 * SAMPLE_RATE as u64 {
        return Err(format!("longer than {MAX_CLIP_MS} ms"));
    }
    if data
        .chunks(BLOCK_ALIGN as usize)
        .any(|b| b.len() >= 4 && b[2] > 88)
    {
        return Err("bad ADPCM step index".into());
    }
    Ok(samples)
}

/// Builds a pack. `clips` are `(id, wav)`; the header's clip list is filled in from them.
pub fn build(
    language: &str,
    label: &str,
    source: &str,
    clips: &[(String, Vec<u8>)],
) -> Result<Vec<u8>, PackError> {
    build_with(language, label, source, clips, REQUIRED_CLIPS)
}

/// [`build`] for a pack with its own required clip set (the speed-camera pack,
/// [`crate::speedcams::VOICE_CLIPS`]).
pub fn build_with(
    language: &str,
    label: &str,
    source: &str,
    clips: &[(String, Vec<u8>)],
    required: &[&str],
) -> Result<Vec<u8>, PackError> {
    build_ordered(language, label, source, None, clips, required)
}

/// [`build_with`] for a speed-camera pack whose early warning is not in the default order
/// ([`Header::order`]). `None`, or the default order itself, writes no `order` field.
pub fn build_ordered(
    language: &str,
    label: &str,
    source: &str,
    order: Option<&[&str]>,
    clips: &[(String, Vec<u8>)],
    required: &[&str],
) -> Result<Vec<u8>, PackError> {
    let order = order
        .filter(|o| *o != ORDER_PARTS.as_slice())
        .map(|o| o.iter().map(|s| s.to_string()).collect());
    let mut entries = Vec::with_capacity(clips.len());
    for (id, wav) in clips {
        let samples = check_clip(wav).map_err(|reason| PackError::BadClip {
            id: id.clone(),
            reason,
        })?;
        entries.push(ClipEntry {
            id: id.clone(),
            len: wav.len() as u32,
            sha256: sha256_hex(wav),
            samples,
        });
    }
    let header = Header {
        v: VERSION,
        language: language.into(),
        label: label.into(),
        source: source.into(),
        order,
        clips: entries,
    };
    let h = serde_json::to_vec(&header).map_err(|e| PackError::BadHeader(e.to_string()))?;
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(h.len() as u32).to_le_bytes());
    out.extend_from_slice(&h);
    for (_, wav) in clips {
        out.extend_from_slice(wav);
    }
    parse_with(&out, required)?;
    Ok(out)
}

/// Parses and checks a whole pack: format, header, every required clip present, every clip's
/// hash and audio format.
pub fn parse(file: &[u8]) -> Result<Pack, PackError> {
    parse_with(file, REQUIRED_CLIPS)
}

/// [`parse`] with another required clip set: the same format and checks, used for packs
/// that are not the prompt pack (the speed-camera pack, [`crate::speedcams::VOICE_CLIPS`]).
pub fn parse_with(file: &[u8], required: &[&str]) -> Result<Pack, PackError> {
    if file.len() > MAX_PACK_BYTES {
        return Err(PackError::TooLarge);
    }
    if file.len() < 12 || &file[..8] != MAGIC {
        return Err(PackError::BadMagic);
    }
    let hlen = u32::from_le_bytes(file[8..12].try_into().unwrap()) as usize;
    if hlen > MAX_HEADER_BYTES || 12 + hlen > file.len() {
        return Err(PackError::BadHeader("length out of range".into()));
    }
    let header: Header = serde_json::from_slice(&file[12..12 + hlen])
        .map_err(|e| PackError::BadHeader(e.to_string()))?;
    if header.v != VERSION {
        return Err(PackError::BadHeader(format!(
            "version {} not supported",
            header.v
        )));
    }
    let lang_ok = (2..=3).contains(&header.language.len())
        && header.language.bytes().all(|b| b.is_ascii_lowercase());
    if !lang_ok {
        return Err(PackError::BadHeader(
            "language must be 2-3 lowercase letters".into(),
        ));
    }
    if header.label.trim().is_empty()
        || header.label.chars().count() > 64
        || header.label.chars().any(char::is_control)
    {
        return Err(PackError::BadHeader(
            "label must be 1-64 printable characters".into(),
        ));
    }
    if header.source.len() > 128 || header.source.chars().any(char::is_control) {
        return Err(PackError::BadHeader("source too long".into()));
    }
    if let Some(o) = &header.order {
        let mut sorted: Vec<&str> = o.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        let mut want = ORDER_PARTS;
        want.sort_unstable();
        if sorted != want {
            return Err(PackError::BadHeader(format!(
                "order must be {} in any order",
                ORDER_PARTS.join(", ")
            )));
        }
    }
    if header.clips.len() > MAX_CLIPS {
        return Err(PackError::BadHeader(format!("more than {MAX_CLIPS} clips")));
    }
    let mut seen = BTreeSet::new();
    let mut spans = Vec::with_capacity(header.clips.len());
    let mut off = 12 + hlen;
    for c in &header.clips {
        if !valid_id(&c.id) || !seen.insert(c.id.as_str()) {
            return Err(PackError::BadHeader(format!(
                "clip id {:?} invalid or repeated",
                c.id
            )));
        }
        let len = c.len as usize;
        let wav = file.get(off..off + len).ok_or(PackError::BadClip {
            id: c.id.clone(),
            reason: "runs past the end".into(),
        })?;
        let bad = |reason: String| PackError::BadClip {
            id: c.id.clone(),
            reason,
        };
        if sha256_hex(wav) != c.sha256 {
            return Err(bad("sha256 differs".into()));
        }
        let samples = check_clip(wav).map_err(bad)?;
        if samples != c.samples {
            return Err(PackError::BadClip {
                id: c.id.clone(),
                reason: "samples differ from the header".into(),
            });
        }
        spans.push((off, len));
        off += len;
    }
    if off != file.len() {
        return Err(PackError::TrailingBytes);
    }
    if let Some(m) = required.iter().find(|id| !seen.contains(**id)) {
        return Err(PackError::MissingClip((*m).to_string()));
    }
    Ok(Pack {
        header,
        spans,
        id: sha256_hex(file),
    })
}

const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX_ADJ: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Decodes a clip that passed [`check_clip`] to 16 kHz mono 16-bit samples, for players
/// that take plain PCM (the stock recorder's `audioplay`, docs/CONTRACTS.md "Speed cameras").
pub fn decode_clip(wav: &[u8]) -> Result<Vec<i16>, String> {
    let samples = check_clip(wav)? as usize;
    let mut data: &[u8] = &[];
    let mut p = 12usize;
    while p + 8 <= wav.len() {
        let len = u32::from_le_bytes(wav[p + 4..p + 8].try_into().unwrap()) as usize;
        if &wav[p..p + 4] == b"data" {
            data = &wav[p + 8..p + 8 + len];
            break;
        }
        p += 8 + len + len % 2;
    }
    let mut out = Vec::with_capacity(samples);
    for block in data.chunks(BLOCK_ALIGN as usize) {
        if block.len() < 4 {
            break;
        }
        let mut pred = i16::from_le_bytes([block[0], block[1]]) as i32;
        // Checked above; clamped as the players run where a panic ends the recorder.
        let mut index = (block[2] as i32).min(88);
        out.push(pred as i16);
        for b in &block[4..] {
            for nib in [b & 0x0f, b >> 4] {
                let step = STEPS[index as usize];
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
                pred = if nib & 8 != 0 {
                    pred - diff
                } else {
                    pred + diff
                }
                .clamp(-32768, 32767);
                index = (index + INDEX_ADJ[(nib & 7) as usize]).clamp(0, 88);
                out.push(pred as i16);
            }
        }
    }
    out.truncate(samples);
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A valid tiny clip: one ADPCM block of silence-ish samples.
    pub fn test_clip(samples: u32) -> Vec<u8> {
        let blocks = (samples as usize)
            .div_ceil(SAMPLES_PER_BLOCK as usize)
            .max(1);
        let data_len = blocks * BLOCK_ALIGN as usize;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&((4 + 28 + 12 + 8 + data_len) as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&20u32.to_le_bytes());
        for v in [0x11u16, 1] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        w.extend_from_slice(&8110u32.to_le_bytes());
        for v in [BLOCK_ALIGN, 4, 2, SAMPLES_PER_BLOCK] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(b"fact");
        w.extend_from_slice(&4u32.to_le_bytes());
        w.extend_from_slice(&samples.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data_len as u32).to_le_bytes());
        w.extend(std::iter::repeat_n(0x11u8, data_len));
        w
    }

    pub fn test_pack(language: &str) -> Vec<u8> {
        let clips: Vec<(String, Vec<u8>)> = REQUIRED_CLIPS
            .iter()
            .map(|id| (id.to_string(), test_clip(400)))
            .collect();
        build(language, "Test voice", "test", &clips).unwrap()
    }

    #[test]
    fn decode_clip_gives_the_fact_sample_count() {
        let pcm = decode_clip(&test_clip(700)).unwrap();
        assert_eq!(pcm.len(), 700);
        assert!(decode_clip(b"RIFF....WAVE").is_err());
    }

    /// A clip with a second data chunk: only one of them would be checked, and the other played.
    /// Its step index of 200 is outside the decoder's table.
    #[test]
    fn a_second_data_chunk_is_refused() {
        let good = test_clip(400);
        let at = good.windows(4).position(|w| w == b"data").unwrap();
        let mut bad_chunk = good[at..].to_vec();
        bad_chunk[8 + 2] = 200;
        for (first, second) in [(&bad_chunk[..], &good[at..]), (&good[at..], &bad_chunk[..])] {
            let clip = [&good[..at], first, second].concat();
            assert_eq!(
                check_clip(&clip),
                Err("more than one data chunk".to_string())
            );
            assert!(decode_clip(&clip).is_err());
            let clips = [("sc_one".to_string(), clip)];
            assert!(matches!(
                build_with("en", "T", "t", &clips, &["sc_one"]),
                Err(PackError::BadClip { .. })
            ));
        }
    }

    #[test]
    fn parse_with_uses_its_own_required_set() {
        let clips = vec![("sc_one".to_string(), test_clip(300))];
        let f = build_with("en", "Speed cameras", "test", &clips, &["sc_one"]).unwrap();
        assert!(parse_with(&f, &["sc_one"]).is_ok());
        assert_eq!(
            parse_with(&f, &["sc_one", "sc_two"]),
            Err(PackError::MissingClip("sc_two".into()))
        );
        assert!(matches!(parse(&f), Err(PackError::MissingClip(_))));
    }

    #[test]
    fn build_then_parse_round_trips() {
        let f = test_pack("hi");
        let p = parse(&f).unwrap();
        assert_eq!(p.header.language, "hi");
        assert_eq!(p.header.clips.len(), REQUIRED_CLIPS.len());
        assert_eq!(p.id, sha256_hex(&f));
        assert_eq!(p.clip(&f, "rear_lost").unwrap(), test_clip(400).as_slice());
        assert!(p.clip(&f, "nope").is_none());
    }

    #[test]
    fn every_kind_of_damage_is_refused() {
        let f = test_pack("en");
        assert_eq!(
            parse(&f[..f.len() - 1]).unwrap_err().reason(),
            "clip more_than_nine: runs past the end"
        );
        let mut extra = f.clone();
        extra.push(0);
        assert_eq!(parse(&extra), Err(PackError::TrailingBytes));
        let mut magic = f.clone();
        magic[7] = b'2';
        assert_eq!(parse(&magic), Err(PackError::BadMagic));
        let mut flipped = f.clone();
        let n = flipped.len();
        flipped[n - 10] ^= 1;
        assert!(
            matches!(parse(&flipped), Err(PackError::BadClip { reason, .. }) if reason == "sha256 differs")
        );
        assert_eq!(
            parse(&vec![0u8; MAX_PACK_BYTES + 1]),
            Err(PackError::TooLarge)
        );
    }

    #[test]
    fn missing_required_clip_and_bad_audio_are_refused() {
        let short: Vec<(String, Vec<u8>)> = REQUIRED_CLIPS[1..]
            .iter()
            .map(|id| (id.to_string(), test_clip(400)))
            .collect();
        assert_eq!(
            build("en", "x", "t", &short),
            Err(PackError::MissingClip("rec_started".into()))
        );
        let mut pcm = test_clip(400);
        pcm[20] = 1; // PCM tag
        assert!(check_clip(&pcm).is_err());
        let too_long = test_clip(16_000 * 16);
        assert!(check_clip(&too_long).unwrap_err().contains("longer"));
        let mut clips: Vec<(String, Vec<u8>)> = REQUIRED_CLIPS
            .iter()
            .map(|id| (id.to_string(), test_clip(400)))
            .collect();
        clips.push(("Bad-Id".into(), test_clip(400)));
        assert!(matches!(
            build("en", "x", "t", &clips),
            Err(PackError::BadHeader(_))
        ));
        assert!(matches!(
            build("english", "x", "t", &clips[..REQUIRED_CLIPS.len()]),
            Err(PackError::BadHeader(_))
        ));
    }

    /// The default order is never written, so a pack built without one is the same bytes as
    /// before the field existed; another order is written, read back and checked.
    #[test]
    fn early_warning_order() {
        let clips = vec![("sc_one".to_string(), test_clip(300))];
        let plain = build_with("en", "T", "t", &clips, &["sc_one"]).unwrap();
        let same = build_ordered("en", "T", "t", Some(&ORDER_PARTS), &clips, &["sc_one"]).unwrap();
        assert_eq!(plain, same);
        let hlen = u32::from_le_bytes(plain[8..12].try_into().unwrap()) as usize;
        assert!(!String::from_utf8_lossy(&plain[12..12 + hlen]).contains("order"));
        let p = parse_with(&plain, &["sc_one"]).unwrap();
        assert_eq!(p.header.order, None);
        assert_eq!(p.header.order(), ["type", "distance", "limit"]);

        let hi = ["distance", "type", "limit"];
        let f = build_ordered("hi", "T", "t", Some(&hi), &clips, &["sc_one"]).unwrap();
        let p = parse_with(&f, &["sc_one"]).unwrap();
        assert_eq!(p.header.order(), hi);

        for bad in [
            &["distance", "type"][..],
            &["distance", "type", "type"],
            &["distance", "type", "limit", "limit"],
            &["distance", "kind", "limit"],
        ] {
            assert!(
                matches!(
                    build_ordered("hi", "T", "t", Some(bad), &clips, &["sc_one"]),
                    Err(PackError::BadHeader(m)) if m.starts_with("order")
                ),
                "{bad:?}"
            );
        }
    }

    /// A header from before `order` existed (the shipped English packs) still parses.
    #[test]
    fn header_without_order_parses() {
        let h: Header = serde_json::from_str(
            r#"{"v":1,"language":"en","label":"English","source":"s","clips":[]}"#,
        )
        .unwrap();
        assert_eq!(h.order, None);
    }

    #[test]
    fn extra_clips_for_newer_firmware_are_kept() {
        let mut clips: Vec<(String, Vec<u8>)> = REQUIRED_CLIPS
            .iter()
            .map(|id| (id.to_string(), test_clip(400)))
            .collect();
        clips.push(("lane_departure".into(), test_clip(800)));
        let f = build("hi", "Ritu", "t", &clips).unwrap();
        assert!(parse(&f).unwrap().clip(&f, "lane_departure").is_some());
    }
}
