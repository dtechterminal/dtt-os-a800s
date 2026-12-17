//! Parsing that belongs in the shared `core/` crate (`dtt-core`, PLAN.md §5,
//! D12) and moves there when camweb starts depending on it: clip names and
//! GPS log lines. These implement the Go camweb's current behaviour (the
//! `camweb_today` cases in contracts/vectors/), not yet the v1 contract.

pub mod clip_name;
pub mod gps_log;
