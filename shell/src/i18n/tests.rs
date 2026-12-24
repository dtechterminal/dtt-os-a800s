use super::*;
use crate::dots;
use crate::model::Settings;
use crate::text;

/// The same reader build.rs uses.
#[path = "../../i18n/parse.rs"]
#[allow(dead_code)]
mod parse;

fn texts() -> parse::Texts {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/i18n");
    let mut out = parse::Texts::default();
    for f in ["places.txt", "screens.txt", "performance.txt"] {
        let src = std::fs::read_to_string(format!("{dir}/{f}")).unwrap();
        parse::parse(f, &src, &mut out).unwrap();
    }
    for e in std::fs::read_dir(dir).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".txt")
            && !["places.txt", "screens.txt", "performance.txt"].contains(&&*name)
        {
            let src = std::fs::read_to_string(format!("{dir}/{name}")).unwrap();
            parse::parse(&name, &src, &mut out).unwrap();
        }
    }
    out
}

/// `{0}`, `{1}` … in `s`, sorted.
fn holes(s: &str) -> Vec<char> {
    let mut v: Vec<char> = s
        .split('{')
        .skip(1)
        .filter(|r| r.as_bytes().get(1) == Some(&b'}'))
        .filter_map(|r| r.chars().next())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

#[test]
fn languages_match_the_files() {
    for (l, (code, _)) in Lang::ALL.iter().zip(parse::LANGUAGES) {
        assert_eq!(l.code(), code);
        assert_eq!(Lang::from_code(code), Some(*l));
        assert!(set(*l));
        assert!(
            text::covers(crate::assets::Font::Line23, name(*l)),
            "{code}"
        );
    }
}

#[test]
fn every_text_is_translated_with_the_same_values() {
    let all = texts();
    assert!(all.texts.len() > 400);
    for t in &all.texts {
        assert!(!t.places.is_empty(), "{}: no place", t.at);
        let want = holes(&t.key);
        let forms = t.key.split(parse::FORMS).count();
        for (i, (code, _)) in parse::LANGUAGES[1..].iter().enumerate() {
            let Some(s) = &t.to[i] else {
                panic!("{}: no {code} for {:?}", t.at, t.key);
            };
            let n = match (forms, *code) {
                (1, _) => 1,
                (_, "ru" | "pl") => 3,
                _ => 2,
            };
            assert_eq!(s.split(parse::FORMS).count(), n, "{}: {code} forms", t.at);
            for f in s.split(parse::FORMS) {
                assert_eq!(holes(f), want, "{}: {code} {f:?}", t.at);
            }
        }
    }
}

/// The string literals that start at `s` (`"a", "b"`), at most `n`.
fn literals(mut s: &str, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    while out.len() < n {
        s = s.trim_start_matches([' ', '\n', ',']);
        let Some(r) = s.strip_prefix('"') else { break };
        let Some(end) = r.find('"') else { break };
        out.push(r[..end].replace("\\u{2026}", "…"));
        s = &r[end + 1..];
    }
    out
}

/// The texts the code asks for, and the ones in the files, are the same.
#[test]
fn the_code_and_the_files_have_the_same_texts() {
    fn visit(dir: &std::path::Path, used: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                visit(&p, used);
                continue;
            }
            let file = p.file_name().unwrap().to_string_lossy().into_owned();
            if file.contains("tests") || p.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let src = std::fs::read_to_string(&p).unwrap();
            let src = src.split("#[cfg(test)]").next().unwrap();
            for line in src.split("//").enumerate().map(|(i, s)| match i {
                0 => s,
                _ => s.split_once('\n').map_or("", |s| s.1),
            }) {
                for (call, n) in [("tr(", 1), ("tx(", 1), ("trf(", 1), ("trn(", 2)] {
                    for (at, _) in line.match_indices(call) {
                        if line[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                            continue;
                        }
                        let args = &line[at + call.len()..];
                        // `trn`'s number comes first.
                        let args = match call {
                            "trn(" => args.find('"').map_or("", |i| &args[i..]),
                            _ => args,
                        };
                        let l = literals(args, n);
                        if l.len() == n {
                            used.push((l.join(parse::FORMS), file.clone()));
                        }
                    }
                }
            }
        }
    }
    let mut used = Vec::new();
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    visit(std::path::Path::new(src), &mut used);
    let all = texts();
    for (u, file) in &used {
        assert!(
            all.texts.iter().any(|t| t.key == *u),
            "src/{file}: {u:?} is not in i18n/*.txt"
        );
    }
    for t in &all.texts {
        assert!(
            used.iter().any(|u| u.0 == t.key),
            "{}: nothing uses {:?}",
            t.at,
            t.key
        );
    }
}

/// Text `t` in the thread's language, as the screen gets it (Hindi and Persian shaped).
fn forms(t: &parse::Text) -> Vec<String> {
    let s = lookup(hash(&[&t.key])).map_or(parse::english(&t.key), |s| s);
    s.split(parse::FORMS).map(str::to_string).collect()
}

#[test]
fn every_text_fits_its_places_in_every_language() {
    let all = texts();
    let mut bad = Vec::new();
    for l in Lang::ALL {
        set(l);
        for t in &all.texts {
            for (name, args) in &t.places {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| match a.strip_prefix('~') {
                        None => a.clone(),
                        Some(k) => {
                            let o = all.texts.iter().find(|o| o.key == k).unwrap();
                            parse::fill(&forms(o).pop().unwrap(), &o.places[0].1)
                        }
                    })
                    .collect();
                let p = all.place(name).unwrap();
                let place = places::ALL.iter().find(|a| a.0 == name).unwrap().1;
                let fonts = place.fonts;
                for f in forms(t) {
                    let s = parse::fill(&f, &args);
                    let ok = if p.lines > 1 {
                        let l = dots::column_lines(&s);
                        l.len() <= p.lines
                            && l.iter().all(|l| !l.contains('…'))
                            && text::covers(fonts[0], &s)
                    } else {
                        let (font, shown) = dots::fitted(fonts, &s, p.room);
                        shown == s && text::covers(font, &s)
                    };
                    if !ok {
                        let w = text::measure(*fonts.last().unwrap(), &s);
                        let i = l as usize;
                        let of = if i == 0 {
                            Some(&t.key)
                        } else {
                            t.to[i - 1].as_ref()
                        };
                        bad.push(format!(
                            "{} {} {name}: {w} > {}: {of:?}",
                            t.at,
                            l.code(),
                            p.room
                        ));
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{}\n{} do not fit",
        bad.join("\n"),
        bad.len()
    );
}

/// The characters only one language's pack has go with it, and the menu can draw the name of
/// the language the camera could change to.
#[test]
fn one_language_is_loaded_at_a_time() {
    use crate::assets::Font;
    let has = |s: &str| text::covers(Font::Lead40, s);
    let mut last = std::rc::Weak::new();
    for l in Lang::ALL.into_iter().chain([Lang::Ru, Lang::En]) {
        assert!(set(l), "{l:?}");
        assert_eq!(lang(), l);
        assert_eq!(last.strong_count(), 0, "{l:?}: the pack before is dropped");
        assert_eq!(pack().is_some(), l != Lang::En);
        last = pack().map_or_else(std::rc::Weak::new, |p| std::rc::Rc::downgrade(&p));
        assert_eq!(has("Телефон Анны"), l == Lang::Ru, "{l:?}");
        assert_eq!(has("José, Łukasz, Işıl"), l != Lang::En, "{l:?}");
        for n in Lang::ALL {
            assert!(text::covers(Font::Line23, name(n)), "{l:?}: {n:?}");
        }
    }
}

/// Without the sim's packs, as on the camera: one file, which may be missing, damaged, for
/// another language, or from another version.
#[test]
fn the_camera_has_one_pack_in_a_file() {
    use crate::assets::{PACKS, STYLES};
    use crate::pack::{build, parts};
    let dir = std::env::temp_dir().join(format!("shell-pack-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("language.dttlang");
    keep_in(&file);
    assert_eq!(reload(Lang::Ru), Err(NO_FILE));
    assert!(has(Lang::En) && !has(Lang::Ru) && !set(Lang::Ru));
    assert_eq!((lang(), tr("PHOTO"), offer()), (Lang::En, "PHOTO", None));

    let ru = PACKS[Lang::Ru as usize - 1];
    std::fs::write(&file, ru).unwrap();
    let o = reload(Lang::Ru).unwrap();
    assert_eq!((o.lang, o.missing, lang()), (Lang::Ru, 0, Lang::Ru));
    assert_eq!((tr("PHOTO"), name(Lang::Ru)), ("ФОТО", "Русский"));
    assert!(!has(Lang::Hi) && !set(Lang::Hi));
    assert_eq!((lang(), name(Lang::Ru)), (Lang::En, "Russian"));

    // Another language's pack replaces the file: what is on the screen stays until the change.
    assert!(set(Lang::Ru));
    std::fs::write(&file, PACKS[Lang::Hi as usize - 1]).unwrap();
    assert_eq!(reload(Lang::Ru).map(|o| o.lang), Ok(Lang::Hi));
    assert_eq!((lang(), tr("PHOTO")), (Lang::Ru, "ФОТО"));
    assert!(set(Lang::Hi) && tr("PHOTO") != "PHOTO" && !has(Lang::Ru));

    // A damaged one is no pack at all.
    std::fs::write(&file, &ru[..ru.len() - 9]).unwrap();
    assert_eq!(reload(Lang::Hi), Err("checksum"));
    assert!(offer().is_none() && set(Lang::En) && !set(Lang::Hi));

    // From another version: one text it does not have, one that shows elsewhere now.
    let [texts, tables, bits] = parts(ru);
    let list = 2 + usize::from(u16::from_le_bytes([texts[0], texts[1]])) + 2;
    let at = |key: &str| {
        let i = KEYS.binary_search(&hash(&[key])).unwrap();
        list + i * 8
    };
    let mut other = texts.clone();
    let gone = u32::from_le_bytes(other[at("PHOTO")..][..4].try_into().unwrap());
    other[at("PHOTO")..][..4].copy_from_slice(&(gone ^ 1).to_le_bytes());
    other[at("STOP") + 4] ^= 1;
    std::fs::write(&file, build("ru", STYLES, [&other, &tables, &bits])).unwrap();
    assert_eq!(reload(Lang::Ru).map(|o| o.missing), Ok(2));
    assert_eq!((tr("PHOTO"), tr("STOP")), ("PHOTO", "STOP"));
    assert_eq!(tr("STOP@lap"), "СТОП");

    // For other text styles, not a file, or too long a text: English.
    std::fs::write(&file, build("ru", STYLES + 1, [&texts, &tables, &bits])).unwrap();
    assert_eq!(reload(Lang::Ru), Err("version"));
    let mut bad = 7u16.to_le_bytes().to_vec();
    bad.extend("Русский".bytes().take(7));
    assert!(Table::load(&bad).is_none() && Table::load(&[]).is_none());
    let long = |n: u16| {
        let mut t = vec![2, 0, b'R', b'u', 1, 0, 1, 2, 3, 4, 5, 6];
        t.extend(n.to_le_bytes());
        t.extend(vec![b'x'; n.into()]);
        t
    };
    assert!(Table::load(&long(MAX_TEXT as u16)).is_some());
    assert!(Table::load(&long(MAX_TEXT as u16 + 1)).is_none());
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("/dev/zero", &file).unwrap();
    assert_eq!(reload(Lang::Ru), Err(NO_FILE));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `shell/packs/` (the app's copies) are this build's: `shell-sim --language-packs shell/packs`.
/// The bitmaps may differ in a rounding between two kinds of computers, the rest may not.
#[test]
fn the_apps_packs_are_up_to_date() {
    for (p, l) in crate::assets::PACKS.iter().zip(&Lang::ALL[1..]) {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/packs");
        let kept = std::fs::read(format!("{dir}/{}.dttlang", l.code())).unwrap_or_default();
        let (h, table, _) = pack::open(&kept).unwrap_or_else(|e| panic!("{l:?}: {e}"));
        assert_eq!((h.lang, table.missing()), (*l, 0));
        let same = pack::parts(p)[0] == pack::parts(&kept)[0];
        assert!(same, "{l:?}: run shell-sim --language-packs shell/packs");
    }
}

#[test]
fn plurals() {
    let f = |l, n| plural(l, n);
    for (n, ru, pl) in [
        (0, 2, 2),
        (1, 0, 0),
        (2, 1, 1),
        (4, 1, 1),
        (5, 2, 2),
        (11, 2, 2),
        (12, 2, 2),
        (21, 0, 2),
        (22, 1, 1),
        (112, 2, 2),
        (124, 1, 1),
    ] {
        assert_eq!((f(Lang::Ru, n), f(Lang::Pl, n)), (ru, pl), "{n}");
    }
    assert_eq!((f(Lang::Es, 0), f(Lang::Pt, 0), f(Lang::Tr, 1)), (1, 0, 0));
    let tries = |n: u32| trn(n, "{0} try left", "{0} tries left", &[]);
    assert_eq!(
        (tries(1), tries(3)),
        ("1 try left".into(), "3 tries left".into())
    );
    set(Lang::Ru);
    assert_eq!(tries(1), "осталась 1 попытка");
    assert_eq!(tries(3), "осталось 3 попытки");
    assert_eq!(tries(5), "осталось 5 попыток");
}

#[test]
fn context_stays_off_the_screen_and_changes_apply_at_once() {
    assert_eq!(tr("STOP@lap"), "STOP");
    set(Lang::Ru);
    assert_eq!((tr("STOP@lap"), tr("STOP")), ("СТОП", "ОСТАНОВИТЕСЬ"));
    set(Lang::En);
    assert_eq!(tr("PHOTO"), "PHOTO");
    assert_eq!(tr("not in the files"), "not in the files");
    assert_eq!(dec(1.5, 1), "1.5");
    set(Lang::Pl);
    assert_eq!(dec(1.5, 1), "1,5");
}

#[test]
fn an_unknown_language_is_english_and_keeps_the_other_settings() {
    let s: Settings = serde_json::from_str(r#"{"language":"xx","driving_view":"speed"}"#).unwrap();
    assert_eq!(
        (s.language, s.driving_view),
        (Lang::En, crate::model::DrivingView::Speed)
    );
    let s: Settings = serde_json::from_str(r#"{"language":7}"#).unwrap();
    assert_eq!(s.language, Lang::En);
    let s: Settings = serde_json::from_str(r#"{"language":"pt"}"#).unwrap();
    assert_eq!(s.language, Lang::Pt);
    assert!(
        serde_json::to_string(&s)
            .unwrap()
            .contains(r#""language":"pt""#)
    );
}

#[test]
fn persian_runs_from_right_to_left_and_numbers_do_not() {
    // Three Persian words.
    let (a, b, c) = ('\u{ec00}', '\u{ec01}', '\u{ec02}');
    let v = |s: &str| visual(s).into_owned();
    assert_eq!(v("62% full"), "62% full");
    assert_eq!(v(&format!("{a} {b}.")), format!(".{b} {a}"));
    assert_eq!(
        v(&format!("{a} 62% · 48.6 GB {b}")),
        format!("{b} 48.6 GB · 62% {a}")
    );
    assert_eq!(v(&format!("{a}: 482 913")), format!("482 913 :{a}"));
    assert_eq!(
        v(&format!("{a} Pixel 8 Pro {b}")),
        format!("{b} Pixel 8 Pro {a}")
    );
    assert_eq!(v(&format!("{a} «{b}» {c}")), format!("{c} «{b}» {a}"));
    assert_eq!(v(&format!("{a} › {b}")), format!("{b} › {a}"));
}
