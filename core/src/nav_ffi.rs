//! UniFFI bindings for the maps (docs/NAVIGATION.md): the camera's `/api/v1/nav` calls on
//! [`DttClient`], and [`DttMapPack`], a pack file on the phone to search and route on.
//! Everything blocks; a route across a country takes seconds: call from `Dispatchers.IO`.

use std::path::Path;
use std::sync::Arc;

use crate::client;
use crate::ffi::{DttClient, DttError, TransferListener, listener_fn};
use crate::navplan::{self, FoundPlace, PackFile, PackInfo, Planned};

fn invalid(detail: String) -> DttError {
    DttError::InvalidInput { detail }
}

#[uniffi::export]
impl DttClient {
    /// `GET /api/v1/nav` (feature `nav`): packs, room, the upload in progress, the route,
    /// where the camera is.
    pub fn nav_status(&self) -> Result<client::NavStatus, DttError> {
        Ok(self.api().nav_status()?)
    }

    /// Sends the pack file at `path` in 4 MiB chunks, going on where an earlier attempt
    /// stopped, then waits until the camera has read it back (`installed`, or `error`).
    /// `listener` as for update packages. Throws `Api(409, moving)`, `Api(413, maps_full)`,
    /// `Api(507, no_space)`; `InvalidInput` for a file that is no pack.
    pub fn nav_upload_pack_file(
        &self,
        path: String,
        listener: Option<Arc<dyn TransferListener>>,
    ) -> Result<client::NavUploadOutcome, DttError> {
        let mut failure = None;
        let out = match &listener {
            Some(l) => {
                let mut progress = listener_fn(&**l, &mut failure);
                self.api()
                    .nav_upload_pack_file(Path::new(&path), &mut progress)
            }
            None => self
                .api()
                .nav_upload_pack_file(Path::new(&path), &mut |_| true),
        };
        match failure {
            Some(e) => Err(e),
            None => Ok(out?),
        }
    }

    /// `DELETE /api/v1/nav/packs/{id}`.
    pub fn nav_remove_pack(&self, id: String) -> Result<client::NavStatus, DttError> {
        Ok(self.api().nav_remove_pack(&id)?)
    }

    /// `PUT /api/v1/nav/route`: the bytes of a [`navplan::PlannedRoute`]. Throws
    /// `Api(400, bad_route)`, `Api(409, pack_missing)`.
    pub fn nav_set_route(&self, route: Vec<u8>) -> Result<client::NavStatus, DttError> {
        Ok(self.api().nav_set_route(&route)?)
    }

    /// `DELETE /api/v1/nav/route`: guidance ends.
    pub fn nav_clear_route(&self) -> Result<client::NavStatus, DttError> {
        Ok(self.api().nav_clear_route()?)
    }

    /// See [`client::ApiClient::nav_remove_addon`].
    pub fn nav_remove_addon(&self) -> Result<client::NavStatus, DttError> {
        Ok(self.api().nav_remove_addon()?)
    }
}

/// What the file at `path` is, from its checked header. Throws `InvalidInput` when it is no
/// map pack (or cannot be read).
#[uniffi::export]
pub fn map_pack_info(path: String) -> Result<PackInfo, DttError> {
    navplan::pack_info(Path::new(&path)).map_err(invalid)
}

/// A map pack file on the phone, open for searching and routing.
#[derive(uniffi::Object)]
pub struct DttMapPack {
    inner: PackFile,
}

#[uniffi::export]
impl DttMapPack {
    /// Opens the pack at `path`. Throws `InvalidInput` when it is no map pack.
    #[uniffi::constructor]
    pub fn open(path: String) -> Result<Arc<Self>, DttError> {
        PackFile::open(Path::new(&path))
            .map(|inner| Arc::new(Self { inner }))
            .map_err(invalid)
    }

    /// What the pack says about itself.
    pub fn info(&self) -> PackInfo {
        self.inner.info()
    }

    /// The place is inside the pack's box.
    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        self.inner.contains(lat, lon)
    }

    /// Places, streets and points by name, best first, at most `max` (100 at most); nearer to
    /// (`near_lat`, `near_lon`) first among equals when both are given.
    pub fn search(
        &self,
        query: String,
        near_lat: Option<f64>,
        near_lon: Option<f64>,
        max: u32,
    ) -> Vec<FoundPlace> {
        self.inner.search(&query, near_lat.zip(near_lon), max)
    }

    /// The fastest route between two places; `course_deg` when the car moves. Throws
    /// `InvalidInput` for a position out of range or a pack that cannot be read.
    pub fn plan(
        &self,
        from_lat: f64,
        from_lon: f64,
        course_deg: Option<f64>,
        to_lat: f64,
        to_lon: f64,
        avoid_tolls: bool,
    ) -> Result<Planned, DttError> {
        self.inner
            .plan(
                (from_lat, from_lon),
                course_deg,
                (to_lat, to_lon),
                avoid_tolls,
            )
            .map_err(invalid)
    }
}
