//! Fragmented MP4 (ISO/IEC 14496-12) for clips and live view.
//!
//! A clip file is `ftyp` + `moov` (the init segment, no samples), then `moof` + `mdat` pairs,
//! appended and never rewritten. Each fragment is self-describing (`tfdt`, default base is
//! `moof`), so any prefix of the file that ends at a fragment boundary is a complete, playable
//! file. That is the whole power-safety argument: the recovery pass ([`crate::recovery`]) only
//! has to cut a damaged tail back to the last good boundary.
//!
//! [`write`] builds boxes; [`parse`] reads them back (recovery, durations, tests).

pub mod parse;
pub mod write;

/// Video timescale (90 kHz, as the live stream of API.md §7).
pub const VIDEO_TIMESCALE: u32 = 90_000;

/// `trun` sample flags of a sync sample (depends on no other).
pub const FLAGS_SYNC: u32 = 0x0200_0000;
/// `trun` sample flags of a non-sync sample (depends on others, `is_non_sync`).
pub const FLAGS_NON_SYNC: u32 = 0x0101_0000;
