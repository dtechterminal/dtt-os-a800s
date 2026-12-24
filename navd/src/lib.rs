//! The navigation add-on (README.md, docs/NAVIGATION.md "An add-on"): `navd` draws the map,
//! follows a route and checks maps and routes. It is not part of the firmware: the app installs
//! it, signed for the firmware release it was built with, when the owner wants navigation.
//!
//! The firmware's programs ([`client`]) ask it over a socket ([`wire`]): the shell for map
//! pictures, speedcamd for the next manoeuvre, camweb whether a map or a route is sound.

pub mod client;
#[cfg(feature = "server")]
pub mod draw;
#[cfg(feature = "server")]
pub mod drive;
#[cfg(feature = "server")]
pub mod server;
pub mod wire;

/// The socket on the camera.
pub const SOCKET: &str = "/tmp/navd.sock";
/// The program's name: the add-on's component, its service and its file.
pub const NAME: &str = "navd";
/// The packs' folder on the camera.
pub const MAPS: &str = "/mnt/mmc/.dtt-maps";
/// An upload camweb wants checked, in that folder (camweb/src/mapstore.rs `PART`).
pub const PART: &str = "upload.part";
/// A route's bytes at most.
pub const MAX_ROUTE_BYTES: usize = 44 + 4 * dtt_nav::session::MAX_EDGES;
