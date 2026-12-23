//! `shell`: the camera display of DTT OS for the 70mai A800S (PLAN §5, §7).
//!
//! Layers, top down: [`shell::Shell`] (navigation, keys, redraw policy) → [`dots`] (the Two
//! dots screens as widget lists; [`screens`] for the boot screen) → [`widget::Compositor`]
//! (damage tracking) → [`gfx`] (CPU drawing) → a [`shell::Display`] (the Linux frame buffer in [`device`], or the simulator's memory panel
//! in [`sim`]). Everything that talks to other services goes through [`shell::Ctl`].

pub mod assets;
pub mod badges;
pub mod device;
pub mod dots;
#[cfg(feature = "sim")]
pub mod gallery;
pub mod gfx;
pub mod i18n;
pub mod input;
#[cfg(feature = "sim")]
pub mod jpeg;
pub mod mapview;
pub mod model;
pub mod navui;
pub mod pack;
pub mod perf;
#[cfg(feature = "sim")]
pub mod png_out;
pub mod screens;
pub mod shell;
pub mod sim;
pub mod startpic;
pub mod text;
#[cfg(feature = "sim")]
pub mod watermark;
pub mod widget;
