//! Every screen of the simulator's scripts in every language: each character has a glyph, no
//! text is shortened, off the screen or over another one.

use super::*;
use crate::gfx::PixelFormat;
use crate::sim::{Sim, parse_script};
use crate::text;
use crate::widget::{Align, Kind};

/// The ink of a line of text: its rectangle and what it says.
fn line(w: &crate::widget::Widget) -> Option<(Rect, crate::assets::Font, &str)> {
    let r = w.rect;
    match &w.kind {
        Kind::Run {
            font,
            text: s,
            x,
            baseline,
            ..
        } => {
            let (up, down) = text::ink(*font, s);
            let w = text::measure(*font, s);
            Some((Rect::new(*x, baseline - up, w, up + down), *font, s))
        }
        Kind::Text {
            font,
            text: s,
            align,
            ..
        } => {
            let w = text::measure(*font, s);
            let x = match align {
                Align::Left => r.x,
                Align::Center => r.x + (r.w - w) / 2,
                Align::Right => r.x + r.w - w,
            };
            let (up, down) = text::ink(*font, s);
            let base = r.y + (r.h + text::cap_height(*font)) / 2;
            Some((Rect::new(x, base - up, w, up + down), *font, s))
        }
        _ => None,
    }
}

fn check(lang: Lang, script: &str) -> Vec<String> {
    check_with(lang, script, |_| {})
}

/// [`check`] on a simulator that `setup` prepared (the map screens' packs).
pub(super) fn check_with(lang: Lang, script: &str, setup: impl Fn(&mut Sim)) -> Vec<String> {
    let steps = parse_script(script).unwrap();
    let settings = Settings {
        language: lang,
        ..Settings::default()
    };
    let mut bad = Vec::new();
    let mut sim = Sim::new(PixelFormat::Argb4444, settings);
    setup(&mut sim);
    sim.run(&steps, |s, name| {
        let mut err =
            |what: &str, s: &str| bad.push(format!("{} {name}: {what}: {s}", lang.code()));
        let widgets = s.shell.build().0;
        let mut seen: Vec<(Rect, &str)> = Vec::new();
        for w in &widgets {
            if let Kind::Fill { .. } | Kind::Shape { .. } = w.kind {
                // What this covers is gone (a banner over a view): the lower part stays.
                for (r, _) in &mut seen {
                    let b = r.intersect(&w.rect);
                    if !b.is_empty() {
                        *r = Rect::new(r.x, b.bottom(), r.w, r.bottom() - b.bottom());
                    }
                }
            }
            let Some((r, font, t)) = line(w) else {
                continue;
            };
            if !text::covers(font, t) {
                err("no glyph", t);
            }
            if t.contains('…') && t != tr("Opening…") {
                err("shortened", t);
            }
            if r.x < 0 || r.x + r.w > W + 4 || r.y < -2 || r.y + r.h > H {
                err("off the screen", &format!("{t} {r:?}"));
            }
            let held = w.rect.y <= r.y && w.rect.bottom() >= r.bottom();
            if !held || w.rect.x > r.x || w.rect.right() < r.right() - 4 {
                err("outside its widget", &format!("{t} {r:?} {:?}", w.rect));
            }
            for o in &seen {
                let b = r.intersect(&o.0);
                // The same words a pixel aside are their own halo (names on the map).
                let halo = o.1 == t && (o.0.x - r.x).abs() <= 2 && (o.0.y - r.y).abs() <= 2;
                if b.w > 3 && b.h > 3 && !halo {
                    err("over another text", &format!("{t} / {}", o.1));
                }
            }
            seen.push((r, t));
        }
    });
    bad
}

#[test]
fn every_screen_in_every_language() {
    let scripts = [
        include_str!("../../sim/screens.script"),
        include_str!("../../sim/performance.script"),
    ];
    let bad: Vec<String> = std::thread::scope(|t| {
        let runs: Vec<_> = Lang::ALL
            .into_iter()
            .map(|l| t.spawn(move || scripts.map(|s| check(l, s)).concat()))
            .collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    assert!(bad.is_empty(), "{}\n{} faults", bad.join("\n"), bad.len());
}

/// `setting language` on the shell socket (camweb, the app) and the menu's Language column: the
/// screen changes at once, and the file keeps the choice.
#[test]
fn the_language_changes_at_once_and_is_kept() {
    let dir = std::env::temp_dir().join(format!("shell-language-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("shell.json");
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.shell.settings_path = Some(file.clone());
    let t = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX,
    };
    s.shell.on_status(
        &json!({"recording": {"state": "recording"}, "gps": {"fix": "3d", "speed_mps": 0.0}}),
        t,
    );
    s.advance(20_000);
    let shows = |s: &Sim, word: &str| {
        let widgets = s.shell.build().0;
        widgets.iter().filter_map(line).any(|(_, _, t)| t == word)
    };
    assert!(shows(&s, "PHOTO"));
    let ok = s.shell.on_ctl("setting language ru", t);
    assert_eq!(ok, json!({"ok": true}));
    assert!(shows(&s, "ФОТО") && !shows(&s, "PHOTO"));
    assert_eq!(Settings::load(&file).language, Lang::Ru);
    assert_eq!(s.shell.on_ctl("settings", t)["values"]["language"], "ru");
    for bad in ["setting language xx", "setting language RU"] {
        assert_eq!(s.shell.on_ctl(bad, t)["error"], "invalid_value");
    }
    assert!(shows(&s, "ФОТО"));
    // The menu goes to English and back.
    s.shell.act(Act::CycleLanguage);
    assert_eq!(Settings::load(&file).language, Lang::En);
    s.shell.act(Act::CycleLanguage);
    assert_eq!(Settings::load(&file).language, Lang::Ru);
    // A language that cannot be saved is not shown.
    s.shell.settings_path = Some(dir.join("missing").join("shell.json"));
    assert_eq!(
        s.shell.on_ctl("setting language es", t)["error"],
        "internal"
    );
    assert_eq!(
        (s.shell.settings.language, i18n::lang()),
        (Lang::Ru, Lang::Ru)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// As on the camera: the phone's pack comes as a file, and only its language can be chosen.
#[test]
fn a_pack_from_the_phone_is_used_without_a_restart() {
    let dir = std::env::temp_dir().join(format!("shell-sent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("language.dttlang");
    i18n::keep_in(&file);
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    let t = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX,
    };
    let styles = format!("{:08x}", crate::assets::STYLES);
    let none = json!({"ok": true, "styles": styles, "language": null, "id": null, "missing": 0});
    assert_eq!(s.shell.on_ctl("language-pack", t), none);
    let r = s.shell.on_ctl("setting language ru", t);
    assert_eq!(r["error"], "no_language_pack");
    s.shell.act(Act::CycleLanguage);
    assert_eq!(s.shell.settings.language, Lang::En);

    std::fs::write(&file, crate::assets::PACKS[Lang::Ru as usize - 1]).unwrap();
    let r = s.shell.on_ctl("language-pack reload", t);
    assert_eq!((&r["language"], &r["missing"]), (&json!("ru"), &json!(0)));
    assert_eq!(i18n::lang(), Lang::En);
    assert_eq!(s.shell.on_ctl("setting language ru", t)["ok"], true);
    assert_eq!(i18n::lang(), Lang::Ru);

    std::fs::write(&file, b"DTTLNG01").unwrap();
    let r = s.shell.on_ctl("language-pack reload", t);
    assert_eq!(
        (&r["error"], &r["message"]),
        (&json!("bad_language_pack"), &json!("length"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}
