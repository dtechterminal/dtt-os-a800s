//! Maps and the route on the camera (API.md §20, feature `nav`).

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ApiClient, ClientError, Req, TransferProgress, api_path, query_of, read_json};

/// One chunk of a map upload.
pub const NAV_CHUNK_BYTES: usize = 4 << 20;
/// How long the camera may take to read a map back after the last chunk.
const VERIFY_WAIT: Duration = Duration::from_secs(180);
const BUSY_WAIT: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_secs(1);

/// A map pack on the camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavPack {
    /// The pack's id (32 hex): a route names the pack it was made on.
    pub id: String,
    /// The region, as the builder named it.
    #[serde(default)]
    pub name: String,
    /// Whose data it is.
    #[serde(default)]
    pub credit: String,
    /// The file's length.
    pub bytes: u64,
    /// When it was built, seconds since 1970.
    #[serde(default)]
    pub built: u64,
    /// The date of the map data, when the pack says.
    #[serde(default)]
    pub data: Option<u64>,
    /// West, south, east, north, degrees.
    #[serde(default)]
    pub bbox: Vec<f64>,
}

/// A map being sent or checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavUpload {
    /// The pack's id.
    pub id: String,
    /// Its length.
    pub size: u64,
    /// What the camera holds of it.
    pub received_bytes: u64,
    /// `receiving`, `verifying` or `failed`.
    pub state: String,
    /// Why it failed: `bad_pack`, `wrong_id` or `unreadable`.
    #[serde(default)]
    pub error: Option<String>,
}

/// The route the camera holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavRoute {
    /// The pack it runs on.
    pub pack: String,
    /// Its length in edges.
    pub edges: u32,
    /// Its driving time, milliseconds.
    #[serde(default)]
    pub ms: u32,
}

/// Where the drive stands (the camera's `nav` section).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavGuidance {
    /// `on`, `off` (off the route) or `arrived`.
    pub state: String,
    /// Changes with every new route the camera found.
    #[serde(default)]
    pub route: u64,
    /// The next manoeuvre (`left`, `roundabout`, `arrive`, ...).
    #[serde(default)]
    pub turn: Option<String>,
    /// The roundabout's exit.
    #[serde(default)]
    pub exit: u32,
    /// Metres to the manoeuvre.
    #[serde(default)]
    pub dist_m: f64,
    /// The road after it, as the pack stores names.
    #[serde(default)]
    pub road: String,
    /// Metres left.
    #[serde(default)]
    pub left_m: f64,
    /// Seconds left.
    #[serde(default)]
    pub left_s: f64,
}

/// Where the camera is (its GPS), for a route to start from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavPosition {
    /// Degrees.
    pub lat: f64,
    /// Degrees.
    pub lon: f64,
    /// Ground speed.
    #[serde(default)]
    pub speed_mps: f64,
    /// Course over ground, when the receiver gives one.
    #[serde(default)]
    pub course_deg: Option<f64>,
}

fn yes() -> bool {
    true
}

/// `GET /api/v1/nav`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavStatus {
    /// The packs on the card.
    #[serde(default)]
    pub packs: Vec<NavPack>,
    /// All packs together at most.
    pub max_bytes: u64,
    /// What the maps folder holds now.
    #[serde(default)]
    pub used_bytes: u64,
    /// Of that, files that are not readable packs.
    #[serde(default)]
    pub other_bytes: u64,
    /// Free on the card; `None` without a card.
    #[serde(default)]
    pub free_bytes: Option<u64>,
    /// A card is in.
    #[serde(default)]
    pub card: bool,
    /// The car moves (maps are not written then); `None`: the camera has no GPS fix.
    #[serde(default)]
    pub moving: Option<bool>,
    /// Where the camera is; `None` without a fix.
    #[serde(default)]
    pub position: Option<NavPosition>,
    /// A map being sent or checked.
    #[serde(default)]
    pub upload: Option<NavUpload>,
    /// The navigation add-on (navd) is on the camera. Without it no map, no route and no
    /// guidance: 409 `addon_missing`. A camera that does not say has navigation built in.
    #[serde(default = "yes")]
    pub addon: bool,
    /// The owner has route guidance on (setting `route_guidance`); off, the camera takes no route.
    #[serde(default)]
    pub guidance_on: bool,
    /// The route the camera holds.
    #[serde(default)]
    pub route: Option<NavRoute>,
    /// Where the drive stands; `None` when nothing follows the route.
    #[serde(default)]
    pub guidance: Option<NavGuidance>,
}

/// How sending a map ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NavUploadOutcome {
    /// The pack's id.
    pub id: String,
    /// Bytes the camera holds.
    pub received_bytes: u64,
    /// The file's length.
    pub size_bytes: u64,
    /// The progress callback asked to stop; send again to go on.
    pub cancelled: bool,
    /// The camera read it back and keeps it.
    pub installed: bool,
    /// Why the camera dropped it (`bad_pack`, `wrong_id`, `unreadable`, or `timeout` when it
    /// did not say in time).
    pub error: Option<String>,
}

/// The id and length of the pack at `path`, from its checked header.
pub fn nav_pack_header(path: &Path) -> Result<dtt_nav::format::Header, ClientError> {
    let mut src = dtt_nav::reader::FileSource::open(path)?;
    dtt_nav::reader::header_of(&mut src).map_err(|e| ClientError::InvalidInput(e.to_string()))
}

impl ApiClient {
    /// `GET /api/v1/nav`: packs, room, the upload in progress, the route.
    pub fn nav_status(&self) -> Result<NavStatus, ClientError> {
        self.json_call("GET", &["nav"], &[], None)
    }

    /// `PUT /api/v1/nav/packs/{id}?offset=&size=`: one chunk (at most 4 MiB), signed with its
    /// own body hash. Returns the bytes the camera now holds. 409 `moving` while the car
    /// moves, 413 `maps_full`, 507 `no_space`, 409 `upload_offset_mismatch`.
    pub fn nav_upload_chunk(
        &self,
        id: &str,
        offset: u64,
        size: Option<u64>,
        chunk: &[u8],
    ) -> Result<u64, ClientError> {
        if chunk.len() > NAV_CHUNK_BYTES {
            return Err(ClientError::InvalidInput("chunk over 4 MiB".into()));
        }
        let mut q = vec![("offset", offset.to_string())];
        if let Some(s) = size {
            q.push(("size", s.to_string()));
        }
        let mut r = Req::new("PUT", api_path(&["nav", "packs", id]));
        r.query = query_of(&q);
        r.body = chunk;
        r.binary = true;
        // A refusal comes before the body is read: wait for the camera to ask for it.
        r.headers.push(("Expect", "100-continue".into()));
        let v: Value = read_json(self.signed_call(&r)?)?;
        v["received_bytes"]
            .as_u64()
            .ok_or_else(|| ClientError::Protocol("upload: no received_bytes".into()))
    }

    /// Sends the pack file at `path` in 4 MiB chunks, going on where an earlier attempt
    /// stopped, then waits until the camera has read it back. `progress` is called before the
    /// first chunk and after each one; returning `false` stops.
    pub fn nav_upload_pack_file(
        &self,
        path: &Path,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<NavUploadOutcome, ClientError> {
        let header = nav_pack_header(path)?;
        let (id, size) = (header.id_hex(), header.file_len);
        let mut file = File::open(path)?;
        let held = |st: &NavStatus| match &st.upload {
            Some(u) if u.id == id && u.size == size && u.state == "receiving" => {
                u.received_bytes.min(size)
            }
            _ => 0,
        };
        let mut offset = held(&self.nav_status()?);
        let outcome = |received, cancelled, installed, error: Option<&str>| NavUploadOutcome {
            id: id.clone(),
            received_bytes: received,
            size_bytes: size,
            cancelled,
            installed,
            error: error.map(str::to_owned),
        };
        let report = |done| TransferProgress {
            bytes_done: done,
            total_bytes: Some(size),
            etag: None,
        };
        if !progress(&report(offset)) {
            return Ok(outcome(offset, true, false, None));
        }
        let mut chunk = vec![0u8; NAV_CHUNK_BYTES];
        let mut resyncs = 0;
        let mut busy_since: Option<Instant> = None;
        while offset < size {
            let n = (size - offset).min(NAV_CHUNK_BYTES as u64) as usize;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut chunk[..n])?;
            let first = (offset == 0).then_some(size);
            match self.nav_upload_chunk(&id, offset, first, &chunk[..n]) {
                Ok(received) => {
                    offset = received;
                    busy_since = None;
                }
                Err(ClientError::Api {
                    status: 409, code, ..
                }) if code == "upload_offset_mismatch" && resyncs < 3 => {
                    resyncs += 1;
                    offset = held(&self.nav_status()?);
                    continue;
                }
                Err(ClientError::Api {
                    status: 409, code, ..
                }) if code == "busy"
                    && busy_since.get_or_insert_with(Instant::now).elapsed() < BUSY_WAIT =>
                {
                    std::thread::sleep(POLL);
                    offset = held(&self.nav_status()?);
                }
                Err(e) => return Err(e),
            }
            if !progress(&report(offset)) && offset < size {
                return Ok(outcome(offset, true, false, None));
            }
        }
        // The camera reads the whole file back before it keeps it.
        let since = Instant::now();
        loop {
            let st = self.nav_status()?;
            match &st.upload {
                Some(u) if u.id == id && u.state == "failed" => {
                    let why = u.error.as_deref().unwrap_or("bad_pack");
                    return Ok(outcome(offset, false, false, Some(why)));
                }
                Some(u) if u.id == id => {}
                _ => {
                    let there = st.packs.iter().any(|p| p.id == id);
                    let why = (!there).then_some("bad_pack");
                    return Ok(outcome(offset, false, there, why));
                }
            }
            if since.elapsed() > VERIFY_WAIT {
                return Ok(outcome(offset, false, false, Some("timeout")));
            }
            std::thread::sleep(POLL);
        }
    }

    /// `DELETE /api/v1/nav/packs/{id}`: the pack, an upload of it and a route on it. 409
    /// `moving` while the car moves.
    pub fn nav_remove_pack(&self, id: &str) -> Result<NavStatus, ClientError> {
        self.json_call("DELETE", &["nav", "packs", id], &[], None)
    }

    /// `PUT /api/v1/nav/route`: the route to drive (`dtt_nav::session::encode`). 400
    /// `bad_route`, 409 `pack_missing` when its map is not on the camera.
    pub fn nav_set_route(&self, route: &[u8]) -> Result<NavStatus, ClientError> {
        let mut r = Req::new("PUT", api_path(&["nav", "route"]));
        r.body = route;
        r.binary = true;
        read_json(self.signed_call(&r)?)
    }

    /// `DELETE /api/v1/nav/route`: guidance ends.
    pub fn nav_clear_route(&self) -> Result<NavStatus, ClientError> {
        self.json_call("DELETE", &["nav", "route"], &[], None)
    }

    /// `DELETE /api/v1/nav/addon`: guidance goes off and the add-on leaves the camera. The maps
    /// stay on its card.
    pub fn nav_remove_addon(&self) -> Result<NavStatus, ClientError> {
        self.json_call("DELETE", &["nav", "addon"], &[], None)
    }
}
