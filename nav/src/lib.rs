//! `dtt_nav`: offline map packs (docs/NAVIGATION.md).
//!
//! - [`format`]: the `DTTMAP01` pack file, its header and sections.
//! - [`build`]: writes a pack from roads, areas and places (used by `tools/navpack` and tests).
//! - [`reader`]: reads a pack in checksummed blocks through a small cache; never memory-mapped.
//! - [`tile`], [`raster`], [`render`]: the map picture.
//! - [`graph`], [`route`], [`matcher`], [`guide`]: the road graph, routes, the car's place on
//!   the road and what to say.
//!
//! Coordinates are micro-degrees in `i32`: `x` is longitude, `y` is latitude.

pub mod build;
pub mod crc;
pub mod fixture;
pub mod follow;
pub mod format;
pub mod geo;
pub mod guide;
pub mod hash;
pub mod matcher;
pub mod raster;
pub mod reader;
pub mod render;
pub mod route;
pub mod search;
pub mod session;
pub mod tile;
pub mod varint;
