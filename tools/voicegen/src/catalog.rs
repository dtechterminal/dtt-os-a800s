//! `voice/catalog.toml` (and `voice/speedcam/catalog.toml`): the engine settings and every
//! clip, in every language.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// Languages the camera speaks. The app's language picks one (UI-13).
pub const LANGS: [&str; 8] = ["en", "hi", "es", "pt", "ru", "tr", "pl", "fa"];
pub const GROUPS: [&str; 9] = [
    "recording",
    "confirm",
    "security",
    "parking",
    "digits",
    "system",
    "speedcam",
    "warning",
    "nav",
];
/// The groups of the driving set (`voice/speedcam/catalog.toml`); the rest are the prompts'.
const DRIVING_GROUPS: [&str; 3] = ["speedcam", "warning", "nav"];
pub const LEVELS: [&str; 2] = ["important", "all"];
/// Longest line we accept: the driver hears it once, at speed.
pub const MAX_CHARS: usize = 120;

/// A clip set: its own catalogue, clips, manifest and packs, and the clips the camera requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Set {
    /// The voice prompts (UI-13): `voice/catalog.toml`.
    Main,
    /// The driving pack: speed-camera alerts (speedcam/README.md), the overspeed and rest
    /// warnings and guidance: `voice/speedcam/catalog.toml`.
    Speedcam,
}

impl Set {
    pub fn parse(s: &str) -> Option<Set> {
        match s {
            "main" => Some(Set::Main),
            "speedcam" => Some(Set::Speedcam),
            _ => None,
        }
    }

    pub fn catalog(self) -> &'static str {
        match self {
            Set::Main => "voice/catalog.toml",
            Set::Speedcam => "voice/speedcam/catalog.toml",
        }
    }

    /// Clips and their manifest.json.
    pub fn clips_dir(self) -> &'static str {
        match self {
            Set::Main => "voice/clips",
            Set::Speedcam => "voice/speedcam/clips",
        }
    }

    /// What the camera refuses a pack without (the catalogue must be this set and [`Set::extra`]).
    pub fn required(self) -> &'static [&'static str] {
        match self {
            Set::Main => dtt_core::voicepack::REQUIRED_CLIPS,
            Set::Speedcam => dtt_core::speedcams::VOICE_CLIPS,
        }
    }

    /// Clips the camera plays when a pack has them and does without (a chime) when not: marked
    /// `optional = true` in the catalogue.
    #[cfg(test)]
    pub fn optional(self) -> Vec<&'static str> {
        match self {
            Set::Main => Vec::new(),
            Set::Speedcam => {
                use dtt_core::{speedcams::OPTIONAL_VOICE_CLIPS, voicepack::GUIDANCE_CLIPS};
                [OPTIONAL_VOICE_CLIPS, GUIDANCE_CLIPS].concat()
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub engine: Engine,
    #[serde(rename = "clip")]
    pub clips: Vec<Clip>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Engine {
    pub name: String,
    pub model: String,
    pub sample_rate: u32,
    pub builtin: String,
    pub voices: BTreeMap<String, Voice>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    /// The Sarvam renderer's settings. Left out for a language that is only imported.
    #[serde(default)]
    pub language_code: String,
    #[serde(default)]
    pub speaker: String,
    pub label: String,
    #[serde(default = "pace_default")]
    pub pace: f64,
    /// Speed-camera set only: the order of the early warning's parts when this language needs
    /// another than `type, distance, limit` (Hindi puts the distance first). Written into the
    /// pack's header (`dtt_core::voicepack::Header::order`).
    #[serde(default)]
    pub order: Option<Vec<String>>,
}

fn pace_default() -> f64 {
    1.0
}

#[derive(Debug, Deserialize)]
pub struct Clip {
    pub id: String,
    pub group: String,
    pub level: String,
    /// The camera takes a pack without it: a language may have no text for it yet, and a clip
    /// that is not rendered is left out of the pack.
    #[serde(default)]
    pub optional: bool,
    /// The line in each of [`LANGS`], by language ([`Catalog::validate`] checks they are all
    /// there and nothing else is).
    #[serde(flatten)]
    pub lines: BTreeMap<String, String>,
}

impl Clip {
    /// Empty when an optional clip has no text in `lang`.
    pub fn text(&self, lang: &str) -> &str {
        self.lines.get(lang).map_or("", String::as_str)
    }
}

impl Catalog {
    /// The voice prompts' catalogue.
    #[cfg(test)]
    pub fn parse(src: &str) -> Result<Catalog, String> {
        Catalog::parse_set(src, Set::Main)
    }

    pub fn parse_set(src: &str, set: Set) -> Result<Catalog, String> {
        let c: Catalog = toml::from_str(src).map_err(|e| format!("catalog: {e}"))?;
        c.validate(set)?;
        Ok(c)
    }

    pub fn validate(&self, set: Set) -> Result<(), String> {
        if self.engine.sample_rate != crate::audio::RATE {
            return Err("engine.sample_rate must be 16000 (the camera's audio-out rate)".into());
        }
        for lang in LANGS {
            let v = self
                .engine
                .voices
                .get(lang)
                .ok_or(format!("engine.voices.{lang} missing"))?;
            if v.speaker.trim().is_empty() != v.language_code.trim().is_empty()
                || !(0.5..=2.0).contains(&v.pace)
            {
                return Err(format!(
                    "engine.voices.{lang}: speaker without language_code (or the other way \
                     round), or pace outside 0.5..2"
                ));
            }
        }
        if !LANGS.contains(&self.engine.builtin.as_str()) {
            return Err(format!(
                "engine.builtin {} is not one of the languages",
                self.engine.builtin
            ));
        }
        for (lang, v) in &self.engine.voices {
            if v.label.trim().is_empty() || v.label.chars().count() > 64 {
                return Err(format!(
                    "engine.voices.{lang}.label must be 1-64 characters"
                ));
            }
            if let Some(o) = &v.order {
                let mut got: Vec<&str> = o.iter().map(String::as_str).collect();
                got.sort_unstable();
                let mut want = dtt_core::voicepack::ORDER_PARTS;
                want.sort_unstable();
                if set != Set::Speedcam || got != want {
                    return Err(format!(
                        "engine.voices.{lang}.order: speed-camera set only, and {} in any order",
                        dtt_core::voicepack::ORDER_PARTS.join(", ")
                    ));
                }
            }
        }
        let mut seen = BTreeSet::new();
        for c in &self.clips {
            let ok_id = !c.id.is_empty()
                && c.id.len() <= 32
                && c.id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !ok_id {
                return Err(format!(
                    "clip id {:?}: use a-z, 0-9 and _ (at most 32)",
                    c.id
                ));
            }
            if !seen.insert(c.id.as_str()) {
                return Err(format!("clip id {} appears twice", c.id));
            }
            if !GROUPS.contains(&c.group.as_str())
                || DRIVING_GROUPS.contains(&c.group.as_str()) != (set == Set::Speedcam)
            {
                return Err(format!("{}: unknown group {}", c.id, c.group));
            }
            if !LEVELS.contains(&c.level.as_str()) {
                return Err(format!("{}: unknown level {}", c.id, c.level));
            }
            if let Some(k) = c.lines.keys().find(|k| !LANGS.contains(&k.as_str())) {
                return Err(format!("{}: unknown field {k}", c.id));
            }
            for lang in LANGS {
                let t = c.text(lang);
                if c.optional && t.is_empty() {
                    continue;
                }
                if t.trim().is_empty() || t.trim() != t {
                    return Err(format!(
                        "{}: {lang} text is empty or has outer spaces",
                        c.id
                    ));
                }
                if t.chars().count() > MAX_CHARS {
                    return Err(format!(
                        "{}: {lang} text longer than {MAX_CHARS} characters",
                        c.id
                    ));
                }
            }
        }
        for d in 0..10 {
            if set == Set::Main && !seen.contains(format!("digit_{d}").as_str()) {
                return Err(format!(
                    "digit_{d} missing (check codes need all ten digits)"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = include_str!("../../../voice/catalog.toml");

    #[test]
    fn the_real_catalog_is_valid() {
        let c = Catalog::parse(REAL).unwrap();
        assert!(c.clips.len() >= 40);
        // Every clip the parking summary and pairing sequences use exists.
        for id in [
            "pair_request",
            "pair_press",
            "parked_many_pre",
            "parked_many_post",
            "more_than_nine",
            "rear_lost",
        ] {
            assert!(c.clips.iter().any(|x| x.id == id), "{id}");
        }
        // Group 1 faults are always heard unless voice is off.
        for id in [
            "rec_stopped",
            "card_missing",
            "card_error",
            "rear_lost",
            "heat_shutdown",
        ] {
            assert_eq!(
                c.clips.iter().find(|x| x.id == id).unwrap().level,
                "important",
                "{id}"
            );
        }
    }

    /// The camera refuses a pack without every clip it plays: the catalogue and the firmware's
    /// list must be the same set.
    #[test]
    fn catalogue_ids_are_the_camera_required_clips() {
        let c = Catalog::parse(REAL).unwrap();
        let ours: BTreeSet<&str> = c.clips.iter().map(|x| x.id.as_str()).collect();
        let camera: BTreeSet<&str> = dtt_core::voicepack::REQUIRED_CLIPS
            .iter()
            .copied()
            .collect();
        assert_eq!(ours, camera);
    }

    const SPEEDCAM: &str = include_str!("../../../voice/speedcam/catalog.toml");

    /// Same for the speed-camera set and speedcamd's list (dtt_core::speedcams::VOICE_CLIPS).
    #[test]
    fn speedcam_catalogue_is_the_speedcam_required_clips() {
        let c = Catalog::parse_set(SPEEDCAM, Set::Speedcam).unwrap();
        let ids = |optional: bool| -> BTreeSet<&str> {
            let of = c.clips.iter().filter(|x| x.optional == optional);
            of.map(|x| x.id.as_str()).collect()
        };
        let camera = |l: &[&'static str]| l.iter().copied().collect::<BTreeSet<&str>>();
        assert_eq!(ids(false), camera(Set::Speedcam.required()));
        assert_eq!(ids(true), camera(&Set::Speedcam.optional()));
        assert!(
            c.clips
                .iter()
                .all(|x| x.id.starts_with("nav_") == (x.group == "nav"))
        );
        // The two sets do not mix.
        assert!(Catalog::parse_set(SPEEDCAM, Set::Main).is_err());
        assert!(Catalog::parse_set(REAL, Set::Speedcam).is_err());
    }

    /// Hindi says the distance first ("साढ़े चार सौ मीटर आगे स्पीड कैमरा।"), English keeps the
    /// default order, and its lines are written for that order.
    #[test]
    fn speedcam_hindi_says_the_distance_first() {
        let c = Catalog::parse_set(SPEEDCAM, Set::Speedcam).unwrap();
        assert_eq!(c.engine.voices["en"].order, None);
        assert_eq!(
            c.engine.voices["hi"].order.as_deref(),
            Some(&["distance".to_string(), "type".into(), "limit".into()][..])
        );
        let hi = |id: &str| {
            c.clips
                .iter()
                .find(|x| x.id == id)
                .unwrap()
                .text("hi")
                .to_string()
        };
        // Distance clips end in "आगे" (ahead) and the type follows it, so no "आगे" twice.
        for d in dtt_core::speedcams::EARLY_DISTANCES_M {
            assert!(hi(&format!("sc_in_{d}")).ends_with("मीटर आगे"), "{d}");
        }
        assert_eq!(hi("sc_in_450"), "साढ़े चार सौ मीटर आगे");
        assert_eq!(hi("sc_in_250"), "ढाई सौ मीटर आगे");
        for id in c
            .clips
            .iter()
            .map(|x| &x.id)
            .filter(|i| i.starts_with("sc_ahead_"))
        {
            assert!(!hi(id).contains("आगे"), "{id}");
        }
        let joined = ["sc_in_450", "sc_ahead_speed", "sc_limit_60"]
            .map(hi)
            .join(" ");
        assert_eq!(joined, "साढ़े चार सौ मीटर आगे स्पीड कैमरा। स्पीड लिमिट साठ।");
    }

    #[test]
    fn a_bad_order_is_refused() {
        let bad = SPEEDCAM.replace(
            r#"order = ["distance", "type", "limit"]"#,
            r#"order = ["distance", "type"]"#,
        );
        assert_ne!(bad, SPEEDCAM);
        assert!(
            Catalog::parse_set(&bad, Set::Speedcam)
                .unwrap_err()
                .contains("order")
        );
        let main = REAL.replace(
            "label = \"English · Kokoro Heart\"",
            "label = \"English · Kokoro Heart\"\norder = [\"distance\", \"type\", \"limit\"]",
        );
        assert_ne!(main, REAL);
        assert!(Catalog::parse(&main).unwrap_err().contains("order"));
    }

    #[test]
    fn duplicates_and_missing_digits_are_refused() {
        let dup = REAL.replace("id = \"rec_stopped\"", "id = \"rec_started\"");
        assert!(Catalog::parse(&dup).unwrap_err().contains("twice"));
        let no7 = REAL.replace("id = \"digit_7\"", "id = \"digit_seven\"");
        assert!(Catalog::parse(&no7).unwrap_err().contains("digit_7"));
        let bad_level = REAL.replacen("level = \"all\"", "level = \"loud\"", 1);
        assert!(Catalog::parse(&bad_level).is_err());
    }
}
