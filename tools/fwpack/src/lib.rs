//! dtt-fwpack: build DTT OS firmware on top of the stock A800S firmware
//! (tools/fwpack/README.md). Pure Rust and in memory, so the same code builds
//! for the command line and for `wasm32-unknown-unknown` (`web/`, the owner's
//! site builds `FW_DR2800.bin` in the browser with it).

pub mod bootenv;
pub mod image;
pub mod lfs;
pub mod sdcard;
pub mod sdset;
pub mod sqfs;
pub mod synth;
pub mod tree;
pub mod uboot;
pub mod vendor;
