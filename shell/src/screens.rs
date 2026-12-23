//! The boot screen and the MISC pictures U-Boot shows (DTT OS style, Roboto). Everything else
//! the camera draws is Two dots ([`crate::dots`]). Pure functions of what they are given, so the
//! simulator and the tests see exactly what the camera draws.

use crate::assets::{Font, Icon};
use crate::gfx::{Rect, Rgba, W};
use crate::text;
use crate::widget::{Align, Kind, Widget};

/// Recording red, for the MISC pictures' warning marks.
#[cfg(feature = "sim")]
const RED: Rgba = Rgba::hex(0xe5484d);

// ------------------------------------------------------------------ boot screen

/// Behind the boot screen: black, as the panel is between the bootloader logo and the shell.
pub const BOOT_BG: Rgba = Rgba::hex(0x000000);
// The DTT OS boot bar colours (the M3 boot screen, `dtt-m3` logo entry 0).
const BOOT_BLUE: Rgba = Rgba::hex(0x4797ff);
const BOOT_WHITE: Rgba = Rgba::hex(0xf9fafa);
const BOOT_DIM: Rgba = Rgba::hex(0x4a4f56);
const BOOT_TEXT: Rgba = Rgba::hex(0x9fa3a8);
const BOOT_TRACK: Rgba = Rgba::hex(0x232426);

/// Where one boot step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// Finished: white.
    Done,
    /// In progress: blue.
    Now,
    /// Not started: grey.
    Later,
}

/// The boot steps' icons: bootloader, kernel, system, memory card, camera, recording, Wi-Fi,
/// ready (the M3 boot bar's eight cells).
pub const BOOT_ICONS: [Icon; 8] = [
    Icon::RocketLaunch,
    Icon::Memory,
    Icon::PowerSettingsNew,
    Icon::SdCard,
    Icon::Videocam,
    Icon::RadioButtonChecked,
    Icon::Wifi,
    Icon::CheckCircle,
];

/// The power-on logo U-Boot shows from MISC (`os/board/a800s/misc/`): the boot screen at its
/// first step, so the shell's boot screen continues it without a jump.
pub fn boot_logo() -> Vec<Widget> {
    let mut steps = BOOT_ICONS.map(|i| (i, Step::Later));
    steps[0].1 = Step::Now;
    boot(&steps, 0.0, "Starting bootloader")
}

/// The DTT OS boot screen: the mark, "DTT OS", a row of step icons, a progress line and what
/// is starting. The M3's boot frame (`dtt-os/bootlogo/CONTRACTS.md` "Frame geometry",
/// 320×240) scaled by 32/15 to the 512-line panel and centred on its 896 columns.
pub fn boot(steps: &[(Icon, Step)], progress: f32, status: &str) -> Vec<Widget> {
    let mut out = Vec::new();
    // Mark: ring centre (160, 63) on the M3, 0.92 px per unit; here (448, 134), 1.92 px.
    out.push(Widget::new(
        Rect::new(W / 2 - 96, 38, 192, 192),
        Kind::Icon {
            icon: Icon::DttMark,
            size: 192,
            color: BOOT_WHITE,
        },
    ));
    // "DTT" bold white, "OS" regular blue, centred as one line; M3 baseline 148, here 316.
    let gap = text::measure(Font::Gsb52, " ");
    let (a, b) = (
        text::measure(Font::Gsb52, "DTT"),
        text::measure(Font::Gsr52, "OS"),
    );
    let x = (W - (a + gap + b)) / 2;
    for (x, w, s, font, color) in [
        (x, a, "DTT", Font::Gsb52, BOOT_WHITE),
        (x + a + gap, b, "OS", Font::Gsr52, BOOT_BLUE),
    ] {
        out.push(Widget::new(
            Rect::new(x - 4, 262, w + 8, 68),
            Kind::TextAt {
                font,
                color,
                text: s.into(),
                baseline: 316,
                align: Align::Left,
            },
        ));
    }
    // Step icons: M3 cells 20 px apart centred on y 186; here 43 px apart on y 397.
    const PITCH: i32 = 43;
    let n = steps.len() as i32;
    let x0 = W / 2 - (n - 1) * PITCH / 2;
    for (i, (icon, step)) in steps.iter().enumerate() {
        let cx = x0 + i as i32 * PITCH;
        out.push(Widget::new(
            Rect::new(cx - 20, 377, 40, 40),
            Kind::Icon {
                icon: *icon,
                size: 32,
                color: match step {
                    Step::Done => BOOT_WHITE,
                    Step::Now => BOOT_BLUE,
                    Step::Later => BOOT_DIM,
                },
            },
        ));
    }
    // Progress line: M3 track x 80..239, y 196, 2 px; here 341 px wide at y 418, 4 px.
    let track = Rect::new(W / 2 - 170, 418, 341, 4);
    out.push(Widget::new(
        track,
        Kind::Shape {
            color: BOOT_TRACK,
            radius: 2,
        },
    ));
    let fill = (track.w as f32 * progress.clamp(0.0, 1.0)).round() as i32;
    if fill > 0 {
        out.push(Widget::new(
            Rect::new(track.x, track.y, fill.max(4), track.h),
            Kind::Shape {
                color: BOOT_WHITE,
                radius: 2,
            },
        ));
    }
    // Caption: M3 baseline 220, here 469.
    out.push(Widget::new(
        Rect::new(40, 440, W - 80, 40),
        Kind::TextAt {
            font: Font::M22,
            color: BOOT_TEXT,
            text: text::fit(Font::M22, status, W - 80),
            baseline: 469,
            align: Align::Center,
        },
    ));
    out
}

/// The owner's start picture in place of the boot screen, with what the camera still waits for
/// at the bottom when that takes long.
pub fn start_picture(crc: u32, caption: Option<&str>) -> Vec<Widget> {
    let mut out = vec![Widget::new(Rect::screen(), Kind::Picture(crc))];
    if let Some(s) = caption {
        let s = text::fit(Font::M22, s, W - 160);
        let w = text::measure(Font::M22, &s) + 48;
        let pill = Rect::new((W - w) / 2, 444, w, 44);
        out.push(Widget::new(
            pill,
            Kind::Fill {
                color: BOOT_BG,
                radius: 22,
            },
        ));
        out.push(Widget::new(
            pill,
            Kind::Text {
                font: Font::M22,
                color: BOOT_WHITE,
                text: s,
                align: Align::Center,
            },
        ));
    }
    out
}

// ------------------------------------------------------------------ MISC update pictures

/// The pictures U-Boot shows from MISC besides the power-on logo (`config.ini` `[LOGO]`
/// `m_sLogoFile1`..`6`), each with the stock picture's meaning, in the boot screen's colours.
/// Static JPEGs written by `shell-sim --misc-pictures` (`os/board/a800s/misc/`); never drawn
/// on the camera by the shell.
#[cfg(feature = "sim")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiscPicture {
    /// `updating.jpg`: an SD-card update is being written.
    Updating,
    /// `update_ok.jpg`: the update worked; the camera restarts.
    UpdateOk,
    /// `update_fail.jpg`: the update failed; the camera restarts.
    UpdateFail,
    /// `update_comf.jpg`: an update is on the card; install it? (cancel left, tick right)
    UpdateConfirm,
    /// `update_in_dc.jpg`: connect the car charger for the update (tick right).
    UpdateNeedsCharger,
    /// `boot_in_dc.jpg`: the battery is too low to start; connect the car charger.
    LowBattery,
}

#[cfg(feature = "sim")]
impl MiscPicture {
    /// Every picture, in `config.ini` order.
    pub const ALL: [MiscPicture; 6] = [
        MiscPicture::Updating,
        MiscPicture::UpdateOk,
        MiscPicture::UpdateFail,
        MiscPicture::UpdateConfirm,
        MiscPicture::UpdateNeedsCharger,
        MiscPicture::LowBattery,
    ];

    /// The MISC file name the picture replaces.
    pub fn file_name(self) -> &'static str {
        match self {
            MiscPicture::Updating => "updating.jpg",
            MiscPicture::UpdateOk => "update_ok.jpg",
            MiscPicture::UpdateFail => "update_fail.jpg",
            MiscPicture::UpdateConfirm => "update_comf.jpg",
            MiscPicture::UpdateNeedsCharger => "update_in_dc.jpg",
            MiscPicture::LowBattery => "boot_in_dc.jpg",
        }
    }

    /// The picture as widgets on the 896×512 scene.
    pub fn widgets(self) -> Vec<Widget> {
        const KEEP_POWERED: &str = "Keep the camera powered and the memory card in. \
                                    Cutting power now can damage the camera.";
        match self {
            MiscPicture::Updating => misc_picture(
                MiscMark::Dtt,
                "Updating",
                &[(KEEP_POWERED, RED)],
                MiscKeys::None,
            ),
            MiscPicture::UpdateOk => misc_picture(
                MiscMark::Ring(Icon::Check, BOOT_BLUE),
                "Update complete",
                &[("The camera is restarting.", BOOT_TEXT)],
                MiscKeys::None,
            ),
            MiscPicture::UpdateFail => misc_picture(
                MiscMark::Ring(Icon::Close, RED),
                "Update failed",
                &[("The camera is restarting.", BOOT_TEXT)],
                MiscKeys::None,
            ),
            MiscPicture::UpdateConfirm => misc_picture(
                MiscMark::Card(BOOT_BLUE),
                "Install the update?",
                &[
                    ("The memory card has a firmware update.", BOOT_TEXT),
                    (KEEP_POWERED, RED),
                ],
                MiscKeys::CancelAndInstall,
            ),
            MiscPicture::UpdateNeedsCharger => misc_picture(
                MiscMark::Battery(BOOT_BLUE),
                "Connect the car charger",
                &[("Keep it connected for the whole update.", BOOT_TEXT)],
                MiscKeys::Ok,
            ),
            MiscPicture::LowBattery => misc_picture(
                MiscMark::Battery(RED),
                "Battery low",
                &[("Connect the car charger to start the camera.", BOOT_TEXT)],
                MiscKeys::None,
            ),
        }
    }
}

/// What a MISC picture shows above its title, in a 144×144 box.
#[cfg(feature = "sim")]
enum MiscMark {
    /// The DTT mark.
    Dtt,
    /// An icon in a ring of its colour.
    Ring(Icon, Rgba),
    /// An upright battery outline with a short charge bar of this colour.
    Battery(Rgba),
    /// A memory card outline of this colour.
    Card(Rgba),
}

/// The key glyphs of a MISC picture, where the stock pictures have them (bottom corners).
#[cfg(feature = "sim")]
enum MiscKeys {
    None,
    /// A tick over the right-hand key.
    Ok,
    /// A cross over the left-hand key, a tick over the right-hand key.
    CancelAndInstall,
}

#[cfg(feature = "sim")]
fn misc_picture(mark: MiscMark, title: &str, body: &[(&str, Rgba)], keys: MiscKeys) -> Vec<Widget> {
    const LINE: i32 = 38;
    let lines: Vec<(String, Rgba)> = body
        .iter()
        .flat_map(|(para, color)| {
            text::wrap(Font::M28, para, 720)
                .into_iter()
                .map(move |l| (l, *color))
        })
        .collect();
    // Mark 144, title baseline 74 below it, body baselines from 52 below that; centred in the
    // height above the key glyphs.
    let height = 144 + 74 + 52 + (lines.len() as i32 - 1).max(0) * LINE + 10;
    let room = if matches!(keys, MiscKeys::None) {
        crate::gfx::H
    } else {
        452
    };
    let top = (room - height) / 2;
    let cx = W / 2;
    let mut out = Vec::new();
    match mark {
        MiscMark::Dtt => out.push(Widget::new(
            Rect::new(cx - 96, top - 36, 192, 192),
            Kind::Icon {
                icon: Icon::DttMark,
                size: 192,
                color: BOOT_WHITE,
            },
        )),
        MiscMark::Ring(icon, color) => {
            out.push(Widget::new(
                Rect::new(cx - 72, top, 144, 144),
                Kind::Frame {
                    color,
                    width: 6,
                    radius: 72,
                },
            ));
            out.push(Widget::new(
                Rect::new(cx - 48, top + 24, 96, 96),
                Kind::Icon {
                    icon,
                    size: 96,
                    color,
                },
            ));
        }
        MiscMark::Battery(bar) => {
            out.push(Widget::new(
                Rect::new(cx - 16, top, 32, 14),
                Kind::Fill {
                    color: BOOT_WHITE,
                    radius: 4,
                },
            ));
            out.push(Widget::new(
                Rect::new(cx - 40, top + 10, 80, 134),
                Kind::Frame {
                    color: BOOT_WHITE,
                    width: 7,
                    radius: 12,
                },
            ));
            out.push(Widget::new(
                Rect::new(cx - 24, top + 114, 48, 14),
                Kind::Fill {
                    color: bar,
                    radius: 4,
                },
            ));
        }
        MiscMark::Card(color) => {
            out.push(Widget::new(
                Rect::new(cx - 52, top + 4, 104, 136),
                Kind::Frame {
                    color,
                    width: 7,
                    radius: 14,
                },
            ));
            for i in 0..4 {
                out.push(Widget::new(
                    Rect::new(cx - 30 + i * 17, top + 24, 9, 30),
                    Kind::Fill { color, radius: 3 },
                ));
            }
        }
    }
    let title_base = top + 144 + 74;
    out.push(Widget::new(
        Rect::new(40, title_base - 48, W - 80, 64),
        Kind::TextAt {
            font: Font::B48,
            color: BOOT_WHITE,
            text: text::fit(Font::B48, title, W - 80),
            baseline: title_base,
            align: Align::Center,
        },
    ));
    for (i, (line, color)) in lines.into_iter().enumerate() {
        let baseline = title_base + 52 + i as i32 * LINE;
        out.push(Widget::new(
            Rect::new(40, baseline - 30, W - 80, 40),
            Kind::TextAt {
                font: Font::M28,
                color,
                text: line,
                baseline,
                align: Align::Center,
            },
        ));
    }
    // The stock pictures' key glyphs (a cross, a tick) sit at (91, 450) and (758, 450) of the
    // 854×480 panel: (93, 480) and (801, 480) on this scene.
    let key = |out: &mut Vec<Widget>, cx: i32, icon: Icon, label: Option<(&str, Align)>| {
        out.push(Widget::new(
            Rect::new(cx - 20, 460, 40, 40),
            Kind::Icon {
                icon,
                size: 32,
                color: BOOT_WHITE,
            },
        ));
        if let Some((label, align)) = label {
            let x = if align == Align::Left {
                cx + 24
            } else {
                cx - 24 - 200
            };
            out.push(Widget::new(
                Rect::new(x, 464, 200, 32),
                Kind::Text {
                    font: Font::M22,
                    color: BOOT_TEXT,
                    text: label.into(),
                    align,
                },
            ));
        }
    };
    match keys {
        MiscKeys::None => {}
        MiscKeys::Ok => key(&mut out, 801, Icon::Check, Some(("OK", Align::Right))),
        MiscKeys::CancelAndInstall => {
            key(&mut out, 93, Icon::Close, Some(("Cancel", Align::Left)));
            key(&mut out, 801, Icon::Check, Some(("Install", Align::Right)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::H;

    fn inside(ws: &[Widget]) {
        let screen = Rect::new(0, 0, W, H);
        for w in ws {
            assert_eq!(
                w.rect.intersect(&screen),
                w.rect,
                "widget off screen: {w:?}"
            );
        }
    }

    #[test]
    fn boot_screen_stays_on_screen() {
        let steps = [(Icon::RocketLaunch, Step::Done); 8];
        inside(&boot(&steps, 1.0, &"Starting ".repeat(40)));
        inside(&boot_logo());
    }

    #[cfg(feature = "sim")]
    #[test]
    fn misc_pictures_fit_and_keep_the_stock_key_glyphs() {
        let mut names: Vec<&str> = MiscPicture::ALL.iter().map(|p| p.file_name()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 6);
        for p in MiscPicture::ALL {
            let ws = p.widgets();
            inside(&ws);
            // Text ends above the key glyphs.
            for w in &ws {
                if let Kind::TextAt { baseline, .. } = w.kind {
                    assert!(baseline < 452, "{p:?}: text at {baseline}");
                }
            }
            let keys: Vec<(Icon, i32)> = ws
                .iter()
                .filter(|w| w.rect.y == 460)
                .filter_map(|w| match w.kind {
                    Kind::Icon { icon, .. } => Some((icon, w.rect.x + w.rect.w / 2)),
                    _ => None,
                })
                .collect();
            let want: &[(Icon, i32)] = match p {
                MiscPicture::UpdateConfirm => &[(Icon::Close, 93), (Icon::Check, 801)],
                MiscPicture::UpdateNeedsCharger => &[(Icon::Check, 801)],
                _ => &[],
            };
            assert_eq!(keys, want, "{p:?}");
        }
    }
}
