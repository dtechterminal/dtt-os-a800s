//! SD-card media model (CONTRACTS "Storage", API.md §8): categories, camera folders and
//! sidecars, clip names, clip ids, media paths and GPS-log lines.
//!
//! The parsers implement the v1 rules of `contracts/vectors/clip_names.json` and
//! `gps_lines.json`, not the Go camweb's looser behaviour.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::time::valid_datetime;

/// Recording category, one folder under the SD root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Category {
    /// `Normal`: loop recording.
    Normal,
    /// `Event`: G-sensor, manual and marked clips (protected).
    Event,
    /// `Parking`.
    Parking,
    /// `Lapse`: time-lapse.
    Lapse,
    /// `Photo`.
    Photo,
}

impl Category {
    /// Every category, in folder order.
    pub const ALL: [Category; 5] = [
        Category::Normal,
        Category::Event,
        Category::Parking,
        Category::Lapse,
        Category::Photo,
    ];

    /// Folder name, which is also the JSON value and the clip-id prefix.
    pub fn folder(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Event => "Event",
            Self::Parking => "Parking",
            Self::Lapse => "Lapse",
            Self::Photo => "Photo",
        }
    }

    /// Category from its folder name.
    pub fn from_folder(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.folder() == s)
    }

    /// Category of a clip type code: `NO`, `EV`, `MK` (marked, from an earlier recorderd; marked
    /// moments are `EV` now, CAMERA-ISSUES R16), `PA`, `TL`,
    /// `PH`. Unknown codes have none (the listing then uses the folder).
    pub fn from_type_code(code: &str) -> Option<Self> {
        Some(match code {
            "NO" => Self::Normal,
            "EV" | "MK" => Self::Event,
            "PA" => Self::Parking,
            "TL" => Self::Lapse,
            "PH" => Self::Photo,
            _ => return None,
        })
    }
}

/// One of the two cameras.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Camera {
    /// `front`, folder `Front`, clip letter `F`.
    Front,
    /// `rear`, folder `Back`, clip letter `B`.
    Rear,
}

impl Camera {
    /// Name in API paths and JSON: `front` or `rear`.
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Front => "front",
            Self::Rear => "rear",
        }
    }

    /// Camera from its API name.
    pub fn from_api_name(s: &str) -> Option<Self> {
        match s {
            "front" => Some(Self::Front),
            "rear" => Some(Self::Rear),
            _ => None,
        }
    }

    /// Folder name: `Front` or `Back`.
    pub fn folder(self) -> &'static str {
        match self {
            Self::Front => "Front",
            Self::Rear => "Back",
        }
    }

    /// Clip-name letter: `F` or `B`.
    pub fn letter(self) -> char {
        match self {
            Self::Front => 'F',
            Self::Rear => 'B',
        }
    }

    fn from_letter(c: u8) -> Option<Self> {
        match c {
            b'F' => Some(Self::Front),
            b'B' => Some(Self::Rear),
            _ => None,
        }
    }
}

/// What a camera folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FolderKind {
    /// `Front`/`Back`: the recordings.
    Recording,
    /// `.s_Front`/`.s_Back`: low-resolution companions.
    LowRes,
    /// `.t_Front`/`.t_Back`: hardware-JPEG thumbnails (new in v1).
    Thumbnail,
    /// `.h_Front`/`.h_Back`: incident manifests and signatures (new in v1).
    Hashes,
}

impl FolderKind {
    /// Folder prefix: empty, `.s_`, `.t_` or `.h_`.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Recording => "",
            Self::LowRes => ".s_",
            Self::Thumbnail => ".t_",
            Self::Hashes => ".h_",
        }
    }
}

/// Folder name of a camera folder, e.g. `.s_Front`.
pub fn camera_folder(kind: FolderKind, camera: Camera) -> String {
    format!("{}{}", kind.prefix(), camera.folder())
}

/// Clip-name extensions (exact case: `mp4|MP4|jpg|JPG|ts|TS`).
pub const CLIP_EXTENSIONS: [&str; 6] = ["mp4", "MP4", "jpg", "JPG", "ts", "TS"];

/// Camera wall time from a clip name: local time without a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalTime {
    /// Year (1000–9999).
    pub year: u16,
    /// Month 1–12.
    pub month: u8,
    /// Day 1–31.
    pub day: u8,
    /// Hour 0–23.
    pub hour: u8,
    /// Minute 0–59.
    pub minute: u8,
    /// Second 0–59.
    pub second: u8,
}

impl LocalTime {
    /// Parses `YYYY-MM-DDTHH:MM:SS` (a real calendar instant, year 1000–9999).
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        let shape = b.len() == 19
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                10 => *c == b'T',
                13 | 16 => *c == b':',
                _ => c.is_ascii_digit(),
            });
        if !shape {
            return None;
        }
        let n = |r: std::ops::Range<usize>| s[r].parse::<u32>().ok();
        Self::from_fields(
            n(0..4)?,
            n(5..7)?,
            n(8..10)?,
            n(11..13)?,
            n(14..16)?,
            n(17..19)?,
        )
    }

    fn from_fields(y: u32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<Self> {
        if !(1000..=9999).contains(&y) || !valid_datetime(y, mo, d, h, mi, s) {
            return None;
        }
        Some(Self {
            year: y as u16,
            month: mo as u8,
            day: d as u8,
            hour: h as u8,
            minute: mi as u8,
            second: s as u8,
        })
    }
}

impl fmt::Display for LocalTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Why a clip name is not a v1 clip name (`error` in the vectors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ClipNameError {
    /// `syntax`: not the shape `TTYYYYMMDD-HHMMSS-NNNNNNC.ext`.
    Syntax,
    /// `date`: the shape matches but the date/time is not a real calendar instant.
    Date,
}

impl ClipNameError {
    /// Error string of the vectors.
    pub fn code(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::Date => "date",
        }
    }
}

impl fmt::Display for ClipNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ClipNameError {}

/// Why clip-name parts cannot be formatted (`expected_error` in the vectors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatError {
    /// `type`: not two uppercase ASCII letters.
    Type,
    /// `index`: outside 0–999999.
    Index,
    /// `camera`: not `front` or `rear`.
    Camera,
    /// `ext`: not one of [`CLIP_EXTENSIONS`].
    Ext,
    /// `local_time`: not `YYYY-MM-DDTHH:MM:SS` or not a real instant.
    LocalTime,
}

impl FormatError {
    /// Error string of the vectors.
    pub fn code(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Index => "index",
            Self::Camera => "camera",
            Self::Ext => "ext",
            Self::LocalTime => "local_time",
        }
    }
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for FormatError {}

/// A parsed v1 clip name, `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClipName {
    /// Type code, two uppercase letters (`NO`, `EV`, `MK`, …; unknown codes are kept).
    pub type_code: String,
    /// Local wall time of the clip start.
    pub local_time: LocalTime,
    /// Clip index 0–999999.
    pub index: u32,
    /// Camera.
    pub camera: Camera,
    /// Extension, exact case.
    pub ext: String,
}

/// Fixed byte layout `TT YYYYMMDD - HHMMSS - NNNNNN C . ext`, camera letter `F` or `B`.
fn shape(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() < 27 || !name.is_char_boundary(26) {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    b[0].is_ascii_uppercase()
        && b[1].is_ascii_uppercase()
        && digits(2..10)
        && b[10] == b'-'
        && digits(11..17)
        && b[17] == b'-'
        && digits(18..24)
        && matches!(b[24], b'F' | b'B')
        && b[25] == b'.'
        && CLIP_EXTENSIONS.contains(&&name[26..])
}

/// True when `name` has the shape of a v1 clip name (no calendar check). The GPS-log parser
/// uses this for its clip column, as the vector generator does.
pub fn is_clip_name_shape(name: &str) -> bool {
    shape(name)
}

impl ClipName {
    /// Parses a v1 clip name.
    pub fn parse(name: &str) -> Result<Self, ClipNameError> {
        if !shape(name) {
            return Err(ClipNameError::Syntax);
        }
        let n = |r: std::ops::Range<usize>| name[r].parse::<u32>().expect("ASCII digits");
        let local_time =
            LocalTime::from_fields(n(2..6), n(6..8), n(8..10), n(11..13), n(13..15), n(15..17))
                .ok_or(ClipNameError::Date)?;
        Ok(Self {
            type_code: name[0..2].to_owned(),
            local_time,
            index: n(18..24),
            camera: Camera::from_letter(name.as_bytes()[24]).expect("checked by shape"),
            ext: name[26..].to_owned(),
        })
    }

    /// Category from the type code, `None` for an unknown code.
    pub fn category(&self) -> Option<Category> {
        Category::from_type_code(&self.type_code)
    }

    /// Name without camera letter and extension, e.g. `NO20261217-101500-000101`.
    pub fn base(&self) -> String {
        let t = &self.local_time;
        format!(
            "{}{:04}{:02}{:02}-{:02}{:02}{:02}-{:06}",
            self.type_code, t.year, t.month, t.day, t.hour, t.minute, t.second, self.index
        )
    }

    /// Clip id `<Category>/<base>`, grouping the front and rear files of one clip. `None` for
    /// an unknown type code.
    pub fn clip_id(&self) -> Option<String> {
        self.category()
            .map(|c| format!("{}/{}", c.folder(), self.base()))
    }

    /// `video` or `photo`, from the extension.
    pub fn media_kind(&self) -> &'static str {
        if self.ext.eq_ignore_ascii_case("jpg") {
            "photo"
        } else {
            "video"
        }
    }

    /// Path of this file in a folder of `category`, e.g. `Event/.s_Front/<name>`.
    pub fn path(&self, category: Category, kind: FolderKind) -> String {
        format!(
            "{}/{}/{}",
            category.folder(),
            camera_folder(kind, self.camera),
            self
        )
    }

    /// Thumbnail sidecar path: `<Category>/.t_<Camera>/<base+letter>.jpg`.
    pub fn thumbnail_path(&self, category: Category) -> String {
        format!(
            "{}/{}/{}{}.jpg",
            category.folder(),
            camera_folder(FolderKind::Thumbnail, self.camera),
            self.base(),
            self.camera.letter()
        )
    }

    /// Incident sidecar paths: `<Category>/.h_<Camera>/<name>.manifest.json` and `.sig`.
    pub fn manifest_paths(&self, category: Category) -> (String, String) {
        let dir = format!(
            "{}/{}",
            category.folder(),
            camera_folder(FolderKind::Hashes, self.camera)
        );
        (
            format!("{dir}/{self}.manifest.json"),
            format!("{dir}/{self}.manifest.sig"),
        )
    }
}

impl fmt::Display for ClipName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}.{}", self.base(), self.camera.letter(), self.ext)
    }
}

/// Formats clip-name parts as the vectors' `format` cases give them: type code, local time
/// `YYYY-MM-DDTHH:MM:SS`, index, camera `front`/`rear`, extension. Checks run in that order of
/// fields: type, index, camera, ext, local time.
pub fn format_clip_name(
    type_code: &str,
    local_time: &str,
    index: i64,
    camera: &str,
    ext: &str,
) -> Result<String, FormatError> {
    if !(type_code.len() == 2 && type_code.bytes().all(|c| c.is_ascii_uppercase())) {
        return Err(FormatError::Type);
    }
    let index = u32::try_from(index)
        .ok()
        .filter(|i| *i <= 999_999)
        .ok_or(FormatError::Index)?;
    let camera = Camera::from_api_name(camera).ok_or(FormatError::Camera)?;
    if !CLIP_EXTENSIONS.contains(&ext) {
        return Err(FormatError::Ext);
    }
    let local_time = LocalTime::parse(local_time).ok_or(FormatError::LocalTime)?;
    Ok(ClipName {
        type_code: type_code.to_owned(),
        local_time,
        index,
        camera,
        ext: ext.to_owned(),
    }
    .to_string())
}

/// True for `GPSData*.txt` log names (`^GPSData[0-9A-Za-z_-]*\.txt$`, as camweb).
pub fn is_gps_log_name(name: &str) -> bool {
    name.strip_prefix("GPSData")
        .and_then(|r| r.strip_suffix(".txt"))
        .is_some_and(|mid| {
            mid.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        })
}

/// A media path that `GET /api/v1/media/{path}` may serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaPath {
    /// `GPSData*.txt` in the SD root.
    GpsLog(String),
    /// `<Category>/<Front|Back|.s_Front|.s_Back>/<file>`.
    Recording {
        /// Category folder.
        category: Category,
        /// `Recording` or `LowRes`.
        kind: FolderKind,
        /// Camera folder.
        camera: Camera,
        /// File name.
        name: String,
    },
}

impl MediaPath {
    /// Checks a path relative to the SD root with the rules of camweb's `resolveMediaPath`:
    /// a GPS log, or a category, a recording or low-res camera folder and a file name that does
    /// not start with `.` and ends in `.mp4`, `.ts`, `.mov`, `.jpg` or `.jpeg` (any case).
    /// Stricter than camweb in one way: no path cleaning, so empty, `.` and `..` segments and
    /// any `..` are refused rather than normalised.
    pub fn parse(rel: &str) -> Option<Self> {
        if rel.contains("..") || rel.contains('\\') || rel.contains('\0') {
            return None;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        match parts.as_slice() {
            [name] if is_gps_log_name(name) => Some(Self::GpsLog((*name).to_owned())),
            [cat, folder, name] => {
                let category = Category::from_folder(cat)?;
                let (kind, cam) = match folder.strip_prefix(".s_") {
                    Some(c) => (FolderKind::LowRes, c),
                    None => (FolderKind::Recording, *folder),
                };
                let camera = match cam {
                    "Front" => Camera::Front,
                    "Back" => Camera::Rear,
                    _ => return None,
                };
                let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
                let media = matches!(ext.as_str(), "mp4" | "ts" | "mov" | "jpg" | "jpeg");
                (media && !name.starts_with('.')).then(|| Self::Recording {
                    category,
                    kind,
                    camera,
                    name: (*name).to_owned(),
                })
            }
            _ => None,
        }
    }
}

impl fmt::Display for MediaPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GpsLog(n) => f.write_str(n),
            Self::Recording {
                category,
                kind,
                camera,
                name,
            } => write!(
                f,
                "{}/{}/{}",
                category.folder(),
                camera_folder(*kind, *camera),
                name
            ),
        }
    }
}

/// Where the fragments of a fragmented MP4 recording are (`GET /api/v1/index/{path}`, API.md
/// §8.8): enough to make it seekable and to fetch any part of it first. Times are the video
/// track's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ClipIndex {
    /// Bytes of the file.
    pub size: u64,
    /// The `ETag` its download has; `None` while it is still being written.
    pub etag: Option<String>,
    /// Bytes before the first fragment (`ftyp` and `moov`).
    pub init_size: u64,
    /// Id of the video track.
    pub track_id: u32,
    /// Ticks a second.
    pub timescale: u32,
    /// The whole fragments, in file order. One that is cut off at the end is left out.
    pub fragments: Vec<ClipFragment>,
}

/// One `moof` with its `mdat`, and what else comes before the next `moof`. In JSON an array:
/// `[offset, size, start, duration, key]`, `key` as [`ClipFragment::key`] (`null` for `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FragmentRow", into = "FragmentRow")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ClipFragment {
    /// First byte in the file.
    pub offset: u64,
    /// Bytes.
    pub size: u64,
    /// Decode time of its first sample, in ticks.
    pub start: u64,
    /// Length in ticks.
    pub duration: u64,
    /// Ticks from its start to its first key frame, where a player can start; `None` without one.
    /// A recorder that cuts fragments by time has them anywhere in a fragment.
    pub key: Option<u64>,
}

type FragmentRow = (u64, u64, u64, u64, Option<u64>);

impl From<FragmentRow> for ClipFragment {
    fn from((offset, size, start, duration, key): FragmentRow) -> Self {
        Self {
            offset,
            size,
            start,
            duration,
            key,
        }
    }
}

impl From<ClipFragment> for FragmentRow {
    fn from(f: ClipFragment) -> Self {
        (f.offset, f.size, f.start, f.duration, f.key)
    }
}

/// One accepted GPS fix, in the units of API.md §8.6 (the log's own units are converted when
/// the line is parsed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GpsPoint {
    /// UTC Unix seconds, from the GPS (Q8).
    pub t: i64,
    /// Latitude in degrees.
    pub lat: f64,
    /// Longitude in degrees.
    pub lon: f64,
    /// Speed in km/h (column 6, cm/s in the log), `None` when not a number.
    pub speed: Option<f64>,
    /// Heading in degrees from north (column 5, 0.01° in the log), `None` when not a number.
    pub heading: Option<f64>,
    /// Columns 7–9 (meaning: Q8), `None` when missing or not a number.
    pub aux: Vec<Option<f64>>,
    /// Clip name in column 10, when it has the clip-name shape.
    pub clip: Option<String>,
}

/// Why a GPS line was rejected (`error` in the vectors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum GpsLineError {
    /// `fields`: fewer than 6 fields.
    Fields,
    /// `ts`: timestamp not 1–12 digits.
    Ts,
    /// `latlon`: latitude or longitude not a plain decimal.
    LatLon,
    /// `zero`: both 0.
    Zero,
    /// `range`: outside ±90/±180 after `ddmm` conversion.
    Range,
}

impl GpsLineError {
    /// Error string of the vectors.
    pub fn code(self) -> &'static str {
        match self {
            Self::Fields => "fields",
            Self::Ts => "ts",
            Self::LatLon => "latlon",
            Self::Zero => "zero",
            Self::Range => "range",
        }
    }
}

/// One line of a GPS log, classified with the v1 rules (API.md §8.6).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum GpsLine {
    /// Blank line.
    Empty,
    /// `$V0n` header; `version` is the text after `$`.
    Header {
        /// e.g. `V02`.
        version: String,
    },
    /// Status other than `A`.
    NoFix {
        /// The status field.
        status: String,
    },
    /// Rejected line.
    Invalid {
        /// Why.
        error: GpsLineError,
    },
    /// A fix.
    Point {
        /// The fix.
        point: GpsPoint,
    },
}

/// v1 plain decimal: `^[+-]?[0-9]+(\.[0-9]+)?$`.
fn plain_decimal(s: &str) -> Option<f64> {
    let d = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = d.split_once('.').unwrap_or((d, "0"));
    let all = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
    (all(int) && all(frac)).then(|| s.parse().ok()).flatten()
}

/// camweb `nmeaToDeg`: a magnitude above `limit` is read as NMEA `ddmm.mmmm`.
fn nmea_to_deg(v: f64, limit: f64) -> f64 {
    if v.abs() <= limit {
        return v;
    }
    let (sign, v) = if v < 0.0 { (-1.0, -v) } else { (1.0, v) };
    let deg = (v / 100.0).floor();
    sign * (deg + (v - deg * 100.0) / 60.0)
}

/// cm/s to km/h. `× 36 / 1000` rather than `× 0.036`: exact for the log's whole cm/s until the
/// final rounding, so 1000 cm/s is exactly 36 km/h.
fn cms_to_kmh(cms: f64) -> f64 {
    cms * 36.0 / 1000.0
}

/// Classifies one GPS log line with the v1 rules (API.md §8.6). The A800S writes
/// `ts,status,lat,lon,heading,speed,…` with the heading in 0.01° and the speed in cm/s (Q8,
/// CAMERA-ISSUES A20); the point carries degrees and km/h.
pub fn parse_gps_line(line: &str) -> GpsLine {
    let line = line.trim();
    if line.is_empty() {
        return GpsLine::Empty;
    }
    if let Some(v) = line.strip_prefix('$') {
        return GpsLine::Header {
            version: v.to_owned(),
        };
    }
    let invalid = |error| GpsLine::Invalid { error };
    let f: Vec<&str> = line.split(',').map(str::trim).collect();
    if f.len() < 6 {
        return invalid(GpsLineError::Fields);
    }
    if f[1] != "A" {
        return GpsLine::NoFix {
            status: f[1].to_owned(),
        };
    }
    if !(1..=12).contains(&f[0].len()) || !f[0].bytes().all(|c| c.is_ascii_digit()) {
        return invalid(GpsLineError::Ts);
    }
    let (Some(lat), Some(lon)) = (plain_decimal(f[2]), plain_decimal(f[3])) else {
        return invalid(GpsLineError::LatLon);
    };
    if lat == 0.0 && lon == 0.0 {
        return invalid(GpsLineError::Zero);
    }
    let (lat, lon) = (nmea_to_deg(lat, 90.0), nmea_to_deg(lon, 180.0));
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return invalid(GpsLineError::Range);
    }
    let num = |i: usize| f.get(i).and_then(|s| plain_decimal(s));
    GpsLine::Point {
        point: GpsPoint {
            t: f[0].parse().expect("1-12 ASCII digits"),
            lat,
            lon,
            speed: num(5).map(cms_to_kmh),
            heading: num(4).map(|h| h / 100.0),
            aux: vec![num(6), num(7), num(8)],
            clip: f
                .get(9)
                .copied()
                .filter(|c| is_clip_name_shape(c))
                .map(str::to_owned),
        },
    }
}

/// Every fix of a whole log, in order.
pub fn parse_gps_log(text: &str) -> Vec<GpsPoint> {
    text.lines()
        .filter_map(|l| match parse_gps_line(l) {
            GpsLine::Point { point } => Some(point),
            _ => None,
        })
        .collect()
}

/// Evenly downsamples to at most `max` points, keeping the first and the last.
pub fn downsample<T: Clone>(points: &[T], max: usize) -> Vec<T> {
    let n = points.len();
    if n <= max {
        return points.to_vec();
    }
    match max {
        0 => Vec::new(),
        1 => vec![points[0].clone()],
        _ => (0..max)
            .map(|k| points[k * (n - 1) / (max - 1)].clone())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_index_json() {
        let ix = ClipIndex {
            size: 900,
            etag: Some("\"900-1\"".into()),
            init_size: 100,
            track_id: 1,
            timescale: 90_000,
            fragments: vec![
                ClipFragment {
                    offset: 100,
                    size: 500,
                    start: 45_000,
                    duration: 45_000,
                    key: Some(3000),
                },
                ClipFragment {
                    offset: 600,
                    size: 300,
                    start: 90_000,
                    duration: 45_000,
                    key: None,
                },
            ],
        };
        let text = serde_json::to_string(&ix).unwrap();
        assert_eq!(
            text,
            r#"{"size":900,"etag":"\"900-1\"","init_size":100,"track_id":1,"timescale":90000,"fragments":[[100,500,45000,45000,3000],[600,300,90000,45000,null]]}"#
        );
        assert_eq!(serde_json::from_str::<ClipIndex>(&text).unwrap(), ix);
    }

    #[test]
    fn media_paths() {
        let ok = [
            "GPSData000001.txt",
            "Event/Front/EV20261217-101642-000201F.mp4",
            "Normal/.s_Back/NO20261217-101500-000101B.MP4",
            "Photo/Front/x.jpeg",
        ];
        for p in ok {
            let m = MediaPath::parse(p).unwrap_or_else(|| panic!("{p}"));
            assert_eq!(m.to_string(), p);
        }
        let bad = [
            "",
            "GPSData.txt.bak",
            "Event/Front/.hidden.mp4",
            "Event/Side/a.mp4",
            "Event/.t_Front/a.jpg",
            "Event/Front/a.txt",
            "Event/Front/../a.mp4",
            "Event//a.mp4",
            "Other/Front/a.mp4",
            "Event/Front/sub/a.mp4",
        ];
        for p in bad {
            assert_eq!(MediaPath::parse(p), None, "{p}");
        }
    }

    #[test]
    fn sidecars() {
        let c = ClipName::parse("EV20261217-101642-000201F.mp4").unwrap();
        assert_eq!(
            c.thumbnail_path(Category::Event),
            "Event/.t_Front/EV20261217-101642-000201F.jpg"
        );
        assert_eq!(
            c.manifest_paths(Category::Event).0,
            "Event/.h_Front/EV20261217-101642-000201F.mp4.manifest.json"
        );
        assert_eq!(
            c.path(Category::Event, FolderKind::LowRes),
            "Event/.s_Front/EV20261217-101642-000201F.mp4"
        );
    }

    fn point(line: &str) -> GpsPoint {
        match parse_gps_line(line) {
            GpsLine::Point { point } => point,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn gps_columns_in_their_real_units() {
        // Column 5 is the heading in 0.01°, column 6 the speed in cm/s.
        let p = point(
            "1797584400,A,12.971600,77.594600,27012,1000,0.01,-0.02,1.00,NO20261217-101500-000101F.mp4,0,0,0",
        );
        assert_eq!(p.t, 1_797_584_400);
        assert_eq!(p.heading, Some(270.12));
        assert_eq!(p.speed, Some(36.0));
        assert_eq!(p.aux, [Some(0.01), Some(-0.02), Some(1.0)]);
        // Columns 5-6 of a camera line (13 Dec drive, position not the real one): heading 109.8°, 2618 cm/s = 94.248 km/h.
        let p = point(
            "1780722632,A,12.972100,77.595100,10980,2618,1.31,2.05,2.60,NO20260606-102649-070189B.mp4,0,0,0",
        );
        assert_eq!(p.heading, Some(109.8));
        assert!((p.speed.unwrap() - 94.248).abs() < 1e-9);
        // Parked, heading at the top of its range; a non-number stays None.
        let p = point("1780722633,A,12.972100,77.595100,35999,0,0,0,0,x,0,0,0");
        assert_eq!((p.heading, p.speed), (Some(359.99), Some(0.0)));
        let p = point("1780722634,A,12.972100,77.595100,abc,,0,0,0,x,0,0,0");
        assert_eq!((p.heading, p.speed), (None, None));
    }

    #[test]
    fn downsampling() {
        let v: Vec<u32> = (0..10).collect();
        assert_eq!(downsample(&v, 3), vec![0, 4, 9]);
        assert_eq!(downsample(&v, 20).len(), 10);
        assert!(downsample(&v, 0).is_empty());
    }
}
