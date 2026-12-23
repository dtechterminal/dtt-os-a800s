//! Text with the pre-rendered glyphs: measuring, drawing, fitting and wrapping.

use crate::assets::{Face, Font, Glyph};
use crate::gfx::{Canvas, Rgba};

fn glyph(d: &Face, ch: char) -> Option<&Glyph> {
    d.glyph(ch)
        .or_else(|| d.glyph('?'))
        .or_else(|| d.glyph(' '))
}

/// Width of `s` in pixels.
pub fn measure(font: Font, s: &str) -> i32 {
    let d = font.face();
    let mut x = 0.0f32;
    let mut prev: Option<char> = None;
    for ch in s.chars() {
        if let Some(p) = prev {
            x += d.kern(p, ch);
        }
        if let Some(g) = glyph(&d, ch) {
            x += g.adv + d.track(ch);
        }
        prev = Some(ch);
    }
    x.round() as i32
}

/// Whether `font` has a glyph for every character of `s`.
pub fn covers(font: Font, s: &str) -> bool {
    let d = font.face();
    s.chars().all(|c| d.glyph(c).is_some())
}

/// How far the ink of `s` reaches above and below its baseline, both positive.
pub fn ink(font: Font, s: &str) -> (i32, i32) {
    let d = font.face();
    s.chars()
        .filter_map(|c| glyph(&d, c))
        .fold((0, 0), |(up, down), g| {
            let (y0, h) = (i32::from(g.y0), i32::from(g.h));
            (up.max(-y0), down.max(y0 + h))
        })
}

/// Ascent and descent (positive) in pixels.
pub fn metrics(font: Font) -> (i32, i32) {
    let d = font.data();
    (d.ascent.round() as i32, (-d.descent).round() as i32)
}

/// Height of capital letters and digits (for centring numbers and labels on pills), the same in
/// every language.
pub fn cap_height(font: Font) -> i32 {
    font.data()
        .glyph('0')
        .or_else(|| font.data().glyph('H'))
        .map_or(0, |g| -i32::from(g.y0))
}

/// Draws `s` with its baseline at `baseline`, starting at `x`. Returns the width.
pub fn draw(c: &mut Canvas, font: Font, x: i32, baseline: i32, s: &str, color: Rgba) -> i32 {
    let d = font.face();
    let mut pen = x as f32;
    let mut prev: Option<char> = None;
    for ch in crate::i18n::visual(s).chars() {
        if let Some(p) = prev {
            pen += d.kern(p, ch);
        }
        if let Some(g) = glyph(&d, ch) {
            if g.w > 0 {
                c.blit_rle(
                    pen.round() as i32 + i32::from(g.x0),
                    baseline + i32::from(g.y0),
                    u32::from(g.w),
                    u32::from(g.h),
                    d.rle(g),
                    color,
                );
            }
            pen += g.adv + d.track(ch);
        }
        prev = Some(ch);
    }
    (pen - x as f32).round() as i32
}

/// `s` shortened with an ellipsis so it fits `max_w`.
pub fn fit(font: Font, s: &str, max_w: i32) -> String {
    if measure(font, s) <= max_w {
        return s.to_string();
    }
    let mut chars: Vec<char> = s.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let t: String = chars.iter().collect::<String>().trim_end().to_string() + "…";
        if measure(font, &t) <= max_w {
            return t;
        }
    }
    "…".to_string()
}

/// Greedy word wrap to `max_w`; words longer than a line are cut with [`fit`].
pub fn wrap(font: Font, s: &str, max_w: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let cand = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if measure(font, &cand) <= max_w {
            cur = cand;
        } else {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            cur = fit(font, word, max_w);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Makes untrusted text (a phone's chosen name) safe to show: only characters the small text
/// styles can draw, no control or bidirectional-override characters, at most `max` characters.
/// Anything else becomes `?`.
pub fn sanitize(s: &str, max: usize) -> String {
    let d = Font::M22.data();
    let out: String = s
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if d.glyph(c).is_some() && !crate::i18n::is_word(c) {
                c
            } else {
                '?'
            }
        })
        .take(max)
        .collect();
    let t = out.trim().to_string();
    if t.is_empty() { "?".to_string() } else { t }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_and_fits() {
        let w = measure(Font::M22, "REC 00:01:23");
        assert!(w > 80 && w < 200, "{w}");
        let f = fit(Font::M22, "A very long phone name that does not fit", 150);
        assert!(f.ends_with('…'));
        assert!(measure(Font::M22, &f) <= 150);
    }

    // M28 has glyphs only with `sim` (build.rs `SIM_ONLY`).
    #[cfg(feature = "sim")]
    #[test]
    fn wraps() {
        let l = wrap(
            Font::M28,
            "Recording has stopped and the last clip is saved.",
            300,
        );
        assert!(l.len() >= 2);
        for line in &l {
            assert!(measure(Font::M28, line) <= 300);
        }
    }

    /// The camera's build (no `sim`) carries no glyphs for the MISC pictures' styles
    /// (build.rs `SIM_ONLY`); the simulator, which draws those pictures, has them all.
    #[test]
    fn misc_picture_styles_only_in_the_simulator() {
        for f in [Font::M28, Font::B48] {
            let n = f.data().glyphs.len();
            if cfg!(feature = "sim") {
                assert!(n > 150, "{f:?}: {n} glyphs");
            } else {
                assert_eq!(n, 0, "{f:?}");
            }
        }
        assert!(
            !Font::M22.data().glyphs.is_empty(),
            "the boot screen's style stays"
        );
    }

    #[test]
    fn sanitizes_untrusted_names() {
        assert_eq!(sanitize("Pixel\u{202e}8\n", 32), "Pixel?8");
        assert_eq!(sanitize("手机", 32), "??");
        assert_eq!(sanitize("   ", 32), "?");
        assert_eq!(sanitize("Café Ñ", 32), "Café Ñ");
        assert_eq!(sanitize(&"x".repeat(100), 24).len(), 24);
    }

    #[test]
    fn digit_styles_have_digits() {
        for f in [
            Font::Clock52,
            Font::Clock300,
            Font::Speed400,
            Font::Code200,
            Font::Num40,
        ] {
            for ch in '0'..='9' {
                assert!(f.data().glyph(ch).is_some(), "{f:?} {ch}");
            }
        }
    }
}
