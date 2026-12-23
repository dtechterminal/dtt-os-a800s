//! voicegen: renders voice/catalog.toml into voice/clips/<lang>/<id>.wav and keeps
//! voice/clips/manifest.json in step. See voice/README.md. `--set speedcam` does the same for
//! the speed-camera alerts: voice/speedcam/catalog.toml, voice/speedcam/clips/, and packs
//! voice/packs/speedcam-<lang>.dttvoice.
//!
//!   voicegen render [--set main|speedcam] [--lang LANG] [--only ID[,ID..]] [--dry-run] [--gap-ms N]
//!   voicegen render --import DIR --label NAME [--set ..] [--lang ..] [--only ..]
//!   voicegen check [--set ..] [--lang LANG] [--allow-missing]
//!   voicegen pack [--set ..] [--lang LANG]  (after check passes for those languages: one DTTVOX01 pack each)
//!   voicegen decode IN.wav OUT.wav

mod audio;
mod catalog;
mod sarvam;

use catalog::{Catalog, LANGS, Set};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const FORMAT: &str = "ima-adpcm-16k-mono";

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
struct Manifest {
    format: String,
    /// lang -> id -> entry
    clips: BTreeMap<String, BTreeMap<String, Entry>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Entry {
    file: String,
    sha256: String,
    samples: u32,
    ms: u32,
    /// Where the audio came from, e.g. `sarvam:bulbul:v4-flash:simran_en_customer` or `import:kokoro-hf_alpha`.
    source: String,
    /// Hash of source + language + text: a changed line or voice makes the clip stale.
    source_key: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn find_root() -> Result<PathBuf, String> {
    let mut d = std::env::current_dir().map_err(|e| e.to_string())?;
    loop {
        if d.join("voice/catalog.toml").is_file() {
            return Ok(d);
        }
        if !d.pop() {
            return Err("voice/catalog.toml not found above the current directory".into());
        }
    }
}

struct Opts {
    set: Set,
    langs: Vec<String>,
    only: Option<Vec<String>>,
    dry_run: bool,
    gap_ms: u64,
    import: Option<PathBuf>,
    label: Option<String>,
    allow_missing: bool,
    rest: Vec<String>,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        set: Set::Main,
        langs: LANGS.iter().map(|s| s.to_string()).collect(),
        only: None,
        dry_run: false,
        gap_ms: 3000,
        import: None,
        label: None,
        allow_missing: false,
        rest: vec![],
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--lang" => {
                let l = val()?;
                if !LANGS.contains(&l.as_str()) {
                    return Err(format!("unknown language {l}"));
                }
                o.langs = vec![l];
            }
            "--set" => {
                let v = val()?;
                o.set = Set::parse(&v).ok_or(format!("unknown set {v} (main, speedcam)"))?;
            }
            "--only" => o.only = Some(val()?.split(',').map(str::to_string).collect()),
            "--dry-run" => o.dry_run = true,
            "--gap-ms" => o.gap_ms = val()?.parse().map_err(|_| "--gap-ms takes a number")?,
            "--import" => o.import = Some(PathBuf::from(val()?)),
            "--label" => o.label = Some(val()?),
            "--allow-missing" => o.allow_missing = true,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => o.rest.push(s.to_string()),
        }
    }
    if o.import.is_some() != o.label.is_some() {
        return Err("--import and --label go together".into());
    }
    Ok(o)
}

fn load(root: &Path, set: Set) -> Result<(Catalog, Manifest), String> {
    let cat = Catalog::parse_set(
        &std::fs::read_to_string(root.join(set.catalog())).map_err(|e| e.to_string())?,
        set,
    )?;
    let mpath = root.join(set.clips_dir()).join("manifest.json");
    let man = if mpath.is_file() {
        serde_json::from_slice(&std::fs::read(&mpath).map_err(|e| e.to_string())?)
            .map_err(|e| format!("manifest: {e}"))?
    } else {
        Manifest {
            format: FORMAT.into(),
            clips: BTreeMap::new(),
        }
    };
    Ok((cat, man))
}

fn source_of(cat: &Catalog, lang: &str, label: Option<&str>) -> String {
    match label {
        Some(l) => format!("import:{l}"),
        None => {
            let v = &cat.engine.voices[lang];
            format!(
                "{}:{}:{}:pace{}",
                cat.engine.name, cat.engine.model, v.speaker, v.pace
            )
        }
    }
}

fn key_of(source: &str, lang: &str, rate: u32, text: &str) -> String {
    sha256(format!("{source}\n{lang}\n{rate}\n{text}").as_bytes())
}

fn render(root: &Path, o: &Opts) -> Result<(), String> {
    let set = o.set;
    let (cat, mut man) = load(root, set)?;
    if cat.engine.name != "sarvam" && o.import.is_none() {
        return Err(format!(
            "engine {} has no client; use --import",
            cat.engine.name
        ));
    }
    let cache = root.join("target/voicegen-cache");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let rate = cat.engine.sample_rate;

    // Work list: clips whose stored key differs from what the catalogue now asks for.
    let mut todo = Vec::new();
    for lang in &o.langs {
        let source = source_of(&cat, lang, o.label.as_deref());
        for c in &cat.clips {
            if o.only.as_ref().is_some_and(|ids| !ids.contains(&c.id)) {
                continue;
            }
            if c.optional && c.text(lang).is_empty() {
                continue;
            }
            let key = key_of(&source, lang, rate, c.text(lang));
            if man
                .clips
                .get(lang)
                .and_then(|m| m.get(&c.id))
                .is_some_and(|e| {
                    e.source_key == key && root.join(set.clips_dir()).join(&e.file).is_file()
                })
            {
                continue;
            }
            todo.push((lang.clone(), c, source.clone(), key));
        }
    }
    let fetch: Vec<_> = todo
        .iter()
        .filter(|(_, _, _, k)| !cache.join(format!("{k}.wav")).is_file())
        .collect();
    let chars: usize = fetch
        .iter()
        .map(|(l, c, _, _)| c.text(l).chars().count())
        .sum();
    eprintln!(
        "{} clips to render, {} to fetch ({} characters)",
        todo.len(),
        fetch.len(),
        chars
    );
    if o.dry_run {
        for (l, c, _, _) in &todo {
            eprintln!("  {l} {:<18} {}", c.id, c.text(l));
        }
        return Ok(());
    }

    let client = if o.import.is_none() && !fetch.is_empty() {
        Some(sarvam::Client::from_env()?)
    } else {
        None
    };
    if o.import.is_none()
        && let Some((l, ..)) = todo
            .iter()
            .find(|(l, ..)| cat.engine.voices[l.as_str()].speaker.is_empty())
    {
        return Err(format!("{l} has no Sarvam speaker; use --import"));
    }

    let mut first = true;
    for (lang, c, source, key) in &todo {
        let raw_path = cache.join(format!("{key}.wav"));
        if !raw_path.is_file() {
            let raw = if let Some(dir) = &o.import {
                let p = dir.join(lang).join(format!("{}.wav", c.id));
                std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?
            } else {
                if !first {
                    std::thread::sleep(Duration::from_millis(o.gap_ms));
                }
                first = false;
                let v = &cat.engine.voices[lang.as_str()];
                let mut tries = 0;
                loop {
                    match client
                        .as_ref()
                        .unwrap()
                        .speak(&cat.engine.model, v, rate, c.text(lang))
                    {
                        Ok(b) => break b,
                        Err(sarvam::Failure::RateLimited(s)) if tries < 3 => {
                            tries += 1;
                            eprintln!("  rate limited, waiting {s} s");
                            std::thread::sleep(Duration::from_secs(s));
                        }
                        Err(sarvam::Failure::RateLimited(_)) => {
                            return Err("Sarvam kept rate limiting; stopped".into());
                        }
                        Err(sarvam::Failure::Fatal(m)) => {
                            save(root, set, &man)?;
                            return Err(format!("{lang}/{}: {m}", c.id));
                        }
                    }
                }
            };
            audio::read_pcm_wav(&raw).map_err(|e| format!("{lang}/{}: {e}", c.id))?;
            std::fs::write(&raw_path, &raw).map_err(|e| e.to_string())?;
        }
        let pcm = audio::read_pcm_wav(&std::fs::read(&raw_path).map_err(|e| e.to_string())?)?;
        let pcm = audio::resample(&pcm, rate);
        let pcm = audio::clean(&pcm).ok_or(format!("{lang}/{}: silent clip", c.id))?;
        let wav = audio::encode_ima_wav(&pcm);
        let file = format!("{lang}/{}.wav", c.id);
        let out = root.join(set.clips_dir()).join(&file);
        std::fs::create_dir_all(out.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&out, &wav).map_err(|e| e.to_string())?;
        let samples = pcm.samples.len() as u32;
        let ms = (samples as u64 * 1000 / rate as u64) as u32;
        eprintln!("  {lang} {:<18} {:>5} ms {:>6} B", c.id, ms, wav.len());
        man.clips.entry(lang.clone()).or_default().insert(
            c.id.clone(),
            Entry {
                file,
                sha256: sha256(&wav),
                samples,
                ms,
                source: source.clone(),
                source_key: key.clone(),
            },
        );
        save(root, set, &man)?;
    }
    save(root, set, &man)
}

fn save(root: &Path, set: Set, man: &Manifest) -> Result<(), String> {
    let mut s = serde_json::to_string_pretty(man).unwrap();
    s.push('\n');
    let dir = root.join(set.clips_dir());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("manifest.json"), s).map_err(|e| e.to_string())
}

/// Offline consistency check: every catalogue clip in `langs` has a current, intact file.
fn check(root: &Path, set: Set, langs: &[String], allow_missing: bool) -> Result<(), String> {
    let (cat, man) = load(root, set)?;
    let (mut missing, mut problems) = (Vec::new(), Vec::new());
    let mut optional = 0;
    if !man.clips.is_empty() && man.format != FORMAT {
        problems.push(format!("manifest format {} is not {FORMAT}", man.format));
    }
    for lang in langs {
        let lang = lang.as_str();
        for c in &cat.clips {
            let Some(e) = man.clips.get(lang).and_then(|m| m.get(&c.id)) else {
                if c.optional {
                    optional += 1;
                    continue;
                }
                missing.push(format!("{lang}/{}", c.id));
                continue;
            };
            let src = if e.source.starts_with("import:") {
                e.source.clone()
            } else {
                source_of(&cat, lang, None)
            };
            if e.source_key != key_of(&src, lang, cat.engine.sample_rate, c.text(lang)) {
                problems.push(format!(
                    "{lang}/{}: stale (text or voice changed; run render)",
                    c.id
                ));
            }
            match std::fs::read(root.join(set.clips_dir()).join(&e.file)) {
                Err(_) => problems.push(format!("{}: file missing", e.file)),
                Ok(b) if sha256(&b) != e.sha256 => {
                    problems.push(format!("{}: sha256 differs from manifest", e.file))
                }
                Ok(b) => match audio::decode_ima_wav(&b) {
                    Ok(p)
                        if p.rate == cat.engine.sample_rate
                            && p.samples.len() as u32 == e.samples => {}
                    _ => problems.push(format!(
                        "{}: does not decode to {} samples at 16 kHz",
                        e.file, e.samples
                    )),
                },
            }
        }
    }
    for (lang, m) in &man.clips {
        for id in m.keys() {
            if !cat.clips.iter().any(|c| &c.id == id) {
                problems.push(format!(
                    "{lang}/{id}: in the manifest but not the catalogue"
                ));
            }
        }
    }
    if optional > 0 {
        eprintln!("{optional} optional clips not rendered (the camera chimes instead)");
    }
    let total = cat.clips.len() * langs.len() - optional;
    eprintln!(
        "{} of {total} clips present, {} missing, {} problems",
        total - missing.len(),
        missing.len(),
        problems.len()
    );
    for p in &problems {
        eprintln!("  {p}");
    }
    if !missing.is_empty() && !allow_missing {
        problems.push(format!(
            "{} clips missing, e.g. {}",
            missing.len(),
            missing[0]
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// Where a language's pack goes: the firmware's built-in one, or the app's assets. Speed-camera
/// packs all go to voice/packs: the phone pushes them (none is in the firmware).
fn pack_path(root: &Path, set: Set, cat: &Catalog, lang: &str) -> PathBuf {
    if set == Set::Speedcam {
        root.join("voice/packs")
            .join(format!("speedcam-{lang}.dttvoice"))
    } else if lang == cat.engine.builtin {
        root.join("voice/packs").join(format!("{lang}.dttvoice"))
    } else {
        root.join("app/phone/src/full/assets/voice")
            .join(format!("{lang}.dttvoice"))
    }
}

/// Builds `DTTVOX01` packs from the checked clips (API §10.6, dtt_core::voicepack).
fn pack(root: &Path, set: Set, langs: &[String]) -> Result<(), String> {
    check(root, set, langs, false)?;
    let (cat, man) = load(root, set)?;
    for lang in langs {
        let entries = &man.clips[lang.as_str()];
        let mut clips = Vec::with_capacity(cat.clips.len());
        for c in &cat.clips {
            let Some(e) = entries.get(&c.id) else {
                // Only an optional clip can be missing here (`check` above).
                continue;
            };
            let wav = std::fs::read(root.join(set.clips_dir()).join(&e.file))
                .map_err(|e| e.to_string())?;
            clips.push((c.id.clone(), wav));
        }
        let sources: std::collections::BTreeSet<&str> =
            entries.values().map(|e| e.source.as_str()).collect();
        let source = sources.into_iter().collect::<Vec<_>>().join("+");
        let voice = &cat.engine.voices[lang.as_str()];
        let order: Option<Vec<&str>> = voice
            .order
            .as_ref()
            .map(|o| o.iter().map(String::as_str).collect());
        let bytes = dtt_core::voicepack::build_ordered(
            lang,
            &voice.label,
            &source,
            order.as_deref(),
            &clips,
            set.required(),
        )
        .map_err(|e| format!("{lang}: {e}"))?;
        let out = pack_path(root, set, &cat, lang);
        std::fs::create_dir_all(out.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&out, &bytes).map_err(|e| e.to_string())?;
        eprintln!(
            "{lang}: {} ({} clips, {} bytes, id {})",
            out.strip_prefix(root).unwrap_or(&out).display(),
            clips.len(),
            bytes.len(),
            &dtt_core::voicepack::sha256_hex(&bytes)[..12]
        );
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = args
        .split_first()
        .ok_or("usage: voicegen render|check|decode …")?;
    let o = parse_opts(rest)?;
    match cmd.as_str() {
        "render" => render(&find_root()?, &o),
        "check" => check(&find_root()?, o.set, &o.langs, o.allow_missing),
        "pack" => pack(&find_root()?, o.set, &o.langs),
        "decode" => {
            let [inp, out] = o.rest.as_slice() else {
                return Err("usage: voicegen decode IN.wav OUT.wav".into());
            };
            let p = audio::decode_ima_wav(&std::fs::read(inp).map_err(|e| e.to_string())?)?;
            std::fs::write(out, audio::write_pcm_wav(&p)).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("voicegen: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("voicegen-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("voice/clips")).unwrap();
        std::fs::write(
            d.join("voice/catalog.toml"),
            include_str!("../../../voice/catalog.toml"),
        )
        .unwrap();
        d
    }

    fn all_langs() -> Vec<String> {
        LANGS.iter().map(|s| s.to_string()).collect()
    }

    /// Synthetic 24 kHz "speech" for every clip in `langs`, laid out the way `--import` reads it.
    fn write_import(src: &Path, langs: &[&str]) {
        write_import_set(src, langs, Set::Main);
    }

    fn write_import_set(src: &Path, langs: &[&str], set: Set) {
        let text = match set {
            Set::Main => include_str!("../../../voice/catalog.toml"),
            Set::Speedcam => include_str!("../../../voice/speedcam/catalog.toml"),
        };
        let cat = Catalog::parse_set(text, set).unwrap();
        for &lang in langs {
            std::fs::create_dir_all(src.join(lang)).unwrap();
            for (i, c) in cat.clips.iter().enumerate() {
                let n = 24_000 / 2;
                let mut s = vec![0i16; 2400];
                s.extend((0..n).map(|k| {
                    (8000.0
                        * (2.0 * std::f64::consts::PI * (300.0 + 10.0 * i as f64) * k as f64
                            / 24_000.0)
                            .sin()) as i16
                }));
                s.extend(vec![0i16; 4800]);
                std::fs::write(
                    src.join(lang).join(format!("{}.wav", c.id)),
                    audio::write_pcm_wav(&audio::Pcm {
                        rate: 24_000,
                        samples: s,
                    }),
                )
                .unwrap();
            }
        }
    }

    /// Import path end to end: synthetic 24 kHz "speech" for every clip, rendered, then checked.
    #[test]
    fn import_render_then_check_then_detect_stale_and_tamper() {
        let root = tmp_root("import");
        let src = root.join("import");
        let cat = Catalog::parse(include_str!("../../../voice/catalog.toml")).unwrap();
        let all = all_langs();
        write_import(&src, &LANGS);
        assert!(
            check(&root, Set::Main, &all, true).is_ok(),
            "empty manifest is fine with --allow-missing"
        );
        assert!(check(&root, Set::Main, &all, false).is_err());

        let o = parse_opts(&[
            "--import".into(),
            src.display().to_string(),
            "--label".into(),
            "test".into(),
        ])
        .unwrap();
        render(&root, &o).unwrap();
        check(&root, Set::Main, &all, false).unwrap();
        let man: Manifest =
            serde_json::from_slice(&std::fs::read(root.join("voice/clips/manifest.json")).unwrap())
                .unwrap();
        assert_eq!(man.clips["hi"].len(), cat.clips.len());
        let e = &man.clips["en"]["rear_lost"];
        assert!((500..700).contains(&e.ms), "{}", e.ms);

        // Packs: built-in English under voice/packs, Hindi in the app's assets; both parse.
        pack(&root, Set::Main, &["en".to_string(), "hi".to_string()]).unwrap();
        let en = std::fs::read(root.join("voice/packs/en.dttvoice")).unwrap();
        let hi = std::fs::read(root.join("app/phone/src/full/assets/voice/hi.dttvoice")).unwrap();
        let (pe, ph) = (
            dtt_core::voicepack::parse(&en).unwrap(),
            dtt_core::voicepack::parse(&hi).unwrap(),
        );
        assert_eq!(
            (pe.header.language.as_str(), ph.header.language.as_str()),
            ("en", "hi")
        );
        assert_eq!(ph.header.label, "हिन्दी · Kokoro Alpha");
        assert_eq!(ph.header.source, "import:test");
        assert!(!root.join("voice/packs/hi.dttvoice").exists());

        // Changing a line makes exactly that clip stale.
        let edited = include_str!("../../../voice/catalog.toml")
            .replace("Rear camera connected.", "Rear camera is back.");
        std::fs::write(root.join("voice/catalog.toml"), edited).unwrap();
        let err = check(&root, Set::Main, &all, false).unwrap_err();
        assert!(
            err.contains("en/rear_back: stale") && !err.contains("hi/rear_back"),
            "{err}"
        );

        // A changed file is caught.
        std::fs::write(
            root.join("voice/catalog.toml"),
            include_str!("../../../voice/catalog.toml"),
        )
        .unwrap();
        let f = root.join("voice/clips/hi/digit_4.wav");
        let mut b = std::fs::read(&f).unwrap();
        let n = b.len();
        b[n - 1] ^= 0x55;
        std::fs::write(&f, b).unwrap();
        assert!(
            check(&root, Set::Main, &all, false)
                .unwrap_err()
                .contains("hi/digit_4.wav: sha256")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One language on its own: English imported, checked and packed while Hindi has no clips.
    #[test]
    fn one_language_checks_and_packs_alone() {
        let root = tmp_root("en-only");
        let src = root.join("import");
        write_import(&src, &["en"]);
        let en = vec!["en".to_string()];
        let mut o = parse_opts(&[
            "--import".into(),
            src.display().to_string(),
            "--label".into(),
            "kokoro-82m:test".into(),
        ])
        .unwrap();
        o.langs = en.clone();
        render(&root, &o).unwrap();
        check(&root, Set::Main, &en, false).unwrap();
        assert!(
            check(&root, Set::Main, &all_langs(), false).is_err(),
            "Hindi is missing"
        );
        assert!(pack(&root, Set::Main, &["hi".to_string()]).is_err());
        pack(&root, Set::Main, &en).unwrap();
        let p = dtt_core::voicepack::parse(
            &std::fs::read(root.join("voice/packs/en.dttvoice")).unwrap(),
        )
        .unwrap();
        assert_eq!(p.header.source, "import:kokoro-82m:test");
        assert!(
            !root
                .join("app/phone/src/full/assets/voice/hi.dttvoice")
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The speed-camera set in both languages: the Hindi pack's header says the distance comes
    /// first, the English one has no `order` (so it is what older firmware takes).
    #[test]
    fn speedcam_packs_carry_their_order() {
        let root = tmp_root("speedcam");
        std::fs::create_dir_all(root.join("voice/speedcam")).unwrap();
        std::fs::write(
            root.join("voice/speedcam/catalog.toml"),
            include_str!("../../../voice/speedcam/catalog.toml"),
        )
        .unwrap();
        let src = root.join("import");
        write_import_set(&src, &LANGS, Set::Speedcam);
        let mut o = parse_opts(&[
            "--set".into(),
            "speedcam".into(),
            "--import".into(),
            src.display().to_string(),
            "--label".into(),
            "test".into(),
        ])
        .unwrap();
        o.langs = all_langs();
        render(&root, &o).unwrap();
        pack(&root, Set::Speedcam, &all_langs()).unwrap();
        let read = |lang: &str| {
            let b =
                std::fs::read(root.join(format!("voice/packs/speedcam-{lang}.dttvoice"))).unwrap();
            dtt_core::voicepack::parse_with(&b, dtt_core::speedcams::VOICE_CLIPS).unwrap()
        };
        let (en, hi) = (read("en"), read("hi"));
        assert_eq!(en.header.order, None);
        assert_eq!(en.header.order(), ["type", "distance", "limit"]);
        assert_eq!(hi.header.order(), ["distance", "type", "limit"]);
        assert!(hi.header.label.starts_with("हिन्दी · "));
        for lang in ["ru", "tr", "pl", "fa"] {
            assert_eq!(read(lang).header.order(), ["distance", "type", "limit"]);
        }
        for lang in LANGS {
            let p = read(lang);
            for id in dtt_core::voicepack::GUIDANCE_CLIPS {
                assert!(p.header.clips.iter().any(|c| c.id == *id), "{lang} {id}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn options() {
        assert!(parse_opts(&["--lang".into(), "fr".into()]).is_err());
        assert!(parse_opts(&["--import".into(), "x".into()]).is_err());
        let o = parse_opts(&["--only".into(), "a,b".into(), "--lang".into(), "hi".into()]).unwrap();
        assert_eq!(o.only.unwrap(), ["a", "b"]);
        assert_eq!(o.langs, ["hi"]);
    }
}
