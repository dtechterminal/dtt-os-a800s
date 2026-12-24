//! `release.json`: the index of one GitHub release (RELEASING.md "How the app finds
//! releases"). The phone app reads it to offer the app update and to push the camera
//! package over `PUT /api/v1/update/package/{sha256}` (API.md §11).
//!
//! ```json
//! {"format":1,"tag":"v1.2.0","version":"1.2.0","published_at":"2026-12-20T12:00:00Z",
//!  "app":[{"flavor":"full","package":"dtt.a800s","version_code":10200,"version_name":"1.2.0",
//!          "asset":"dtt-a800s-full-1.2.0.apk","sha256":"…","size":123,"cert_sha256":"…"},
//!         {"flavor":"live","package":"dtt.a800s.live",…}],
//!  "camera":{"version":"1.2.0","counter":10200,"min_counter":10200,"asset":"dtt-dashcam-1.2.0.dttpkg",
//!            "sha256":"…","size":123,"release_key_id":"b5b793aaa3814bcc","scope":"reboot"},
//!  "addons":[{"name":"navd","version":"1.2.0","counter":10200,
//!             "asset":"dtt-navigation-1.2.0.dttpkg","sha256":"…","size":123,
//!             "release_key_id":"b5b793aaa3814bcc"}]}
//! ```
//!
//! The camera fields come from the signed manifest of the package, after the same
//! signature and payload checks the camera runs, so the index cannot disagree with it. So do
//! the add-ons' (updater/README.md "Add-ons"), which belong to exactly this camera release.
//! Field order is fixed (struct order), one line, newline at the end.

use dtt_updater::keys::Keyring;
use dtt_updater::package::Package;
use serde::Serialize;

use crate::sha256_hex;

/// `format` of release.json. A reader must refuse a format it does not know.
pub const INDEX_FORMAT: u32 = 1;

/// The app packages one release carries, by flavour (app/phone/build.gradle.kts).
pub const APP_FLAVORS: &[(&str, &str)] = &[("full", "dtt.a800s"), ("live", "dtt.a800s.live")];

#[derive(Serialize)]
struct Index<'a> {
    format: u32,
    tag: &'a str,
    version: &'a str,
    published_at: &'a str,
    app: Vec<AppEntry>,
    camera: CameraEntry,
    addons: Vec<AddonEntry>,
}

#[derive(Serialize)]
struct AddonEntry {
    name: String,
    version: String,
    counter: u64,
    asset: String,
    sha256: String,
    size: u64,
    release_key_id: String,
}

/// One add-on package of the release.
pub struct AddonInput<'a> {
    /// Its component's name (`navd`).
    pub name: &'a str,
    pub asset: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Serialize)]
struct AppEntry {
    flavor: String,
    package: String,
    version_code: u64,
    version_name: String,
    asset: String,
    sha256: String,
    size: u64,
    cert_sha256: String,
}

#[derive(Serialize)]
struct CameraEntry {
    version: String,
    counter: u64,
    min_counter: u64,
    asset: String,
    sha256: String,
    size: u64,
    release_key_id: String,
    scope: String,
}

/// One APK of the release, as the workflow read it from the signed file.
pub struct AppInput<'a> {
    pub flavor: &'a str,
    pub package: &'a str,
    pub version_code: u64,
    pub version_name: &'a str,
    /// Asset (file) name in the release.
    pub asset: &'a str,
    pub bytes: &'a [u8],
    /// SHA-256 of the signing certificate (the current signer, after rotation).
    pub cert_sha256: &'a str,
}

pub struct IndexInput<'a> {
    pub tag: &'a str,
    /// RFC 3339 UTC, `YYYY-MM-DDTHH:MM:SSZ`.
    pub published_at: &'a str,
    pub camera_asset: &'a str,
    pub camera_bytes: &'a [u8],
    /// The release public key the package must verify with.
    pub public_key: &'a [u8; 32],
    pub apps: Vec<AppInput<'a>>,
    pub addons: Vec<AddonInput<'a>>,
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_rfc3339_utc(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// A file name the release serves: no path, nothing a URL would need to escape.
fn is_asset_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

/// Builds release.json (one line and a newline) after checking every input.
pub fn release_index(input: &IndexInput) -> Result<String, String> {
    let version = input
        .tag
        .strip_prefix('v')
        .ok_or_else(|| format!("tag {:?} does not start with v", input.tag))?;
    if !is_rfc3339_utc(input.published_at) {
        return Err(format!(
            "published_at {:?} is not YYYY-MM-DDTHH:MM:SSZ",
            input.published_at
        ));
    }

    // Camera: exactly what the camera checks (signature, then every payload).
    let kr =
        Keyring::from_hex_list(&dtt_updater::hex(input.public_key)).map_err(|e| e.to_string())?;
    let mut cur = std::io::Cursor::new(input.camera_bytes);
    let p = Package::open(&mut cur, &kr).map_err(|e| format!("camera package: {e}"))?;
    p.check_payloads(&mut cur)
        .map_err(|e| format!("camera package: {e}"))?;
    let m = &p.manifest;
    if m.version != version {
        return Err(format!(
            "camera package version {} is not the tag's {version}",
            m.version
        ));
    }
    if !is_asset_name(input.camera_asset) {
        return Err(format!("bad asset name {:?}", input.camera_asset));
    }
    let scope = serde_json::to_value(m.restart)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or("manifest restart scope")?;
    let camera = CameraEntry {
        version: m.version.clone(),
        counter: m.counter,
        min_counter: m.min_counter,
        asset: input.camera_asset.into(),
        sha256: sha256_hex(input.camera_bytes),
        size: input.camera_bytes.len() as u64,
        release_key_id: p.key_id.clone(),
        scope,
    };

    // Add-ons: signed with the same key, one component, for exactly this release.
    let mut addons = Vec::new();
    for a in &input.addons {
        let bad = |e: &dyn std::fmt::Display| format!("add-on {}: {e}", a.name);
        let mut cur = std::io::Cursor::new(a.bytes);
        let p = Package::open(&mut cur, &kr).map_err(|e| bad(&e))?;
        p.check_payloads(&mut cur).map_err(|e| bad(&e))?;
        let am = &p.manifest;
        if am.version != m.version || am.counter != m.counter {
            return Err(bad(&format!(
                "for {} ({}), the camera package is {} ({})",
                am.version, am.counter, m.version, m.counter
            )));
        }
        if am.components.len() != 1 || am.components[0].name != a.name {
            return Err(bad(&"the package holds something else"));
        }
        if !is_asset_name(a.asset) {
            return Err(bad(&format!("bad asset name {:?}", a.asset)));
        }
        addons.push(AddonEntry {
            name: a.name.into(),
            version: am.version.clone(),
            counter: am.counter,
            asset: a.asset.into(),
            sha256: sha256_hex(a.bytes),
            size: a.bytes.len() as u64,
            release_key_id: p.key_id.clone(),
        });
    }

    // Apps: one per flavour, in APP_FLAVORS order.
    let mut app = Vec::new();
    for (flavor, package) in APP_FLAVORS {
        let found: Vec<&AppInput> = input.apps.iter().filter(|a| a.flavor == *flavor).collect();
        let [a] = found[..] else {
            return Err(format!(
                "need exactly one {flavor} APK, got {}",
                found.len()
            ));
        };
        if a.package != *package {
            return Err(format!(
                "{flavor} APK is package {}, expected {package}",
                a.package
            ));
        }
        if a.version_name != version {
            return Err(format!(
                "{flavor} APK versionName {} is not the tag's {version}",
                a.version_name
            ));
        }
        if a.version_code == 0 {
            return Err(format!("{flavor} APK versionCode is 0"));
        }
        if !is_hex64(a.cert_sha256) {
            return Err(format!("{flavor} APK cert_sha256 is not 64 lowercase hex"));
        }
        if !is_asset_name(a.asset) {
            return Err(format!("bad asset name {:?}", a.asset));
        }
        app.push(AppEntry {
            flavor: (*flavor).into(),
            package: a.package.into(),
            version_code: a.version_code,
            version_name: a.version_name.into(),
            asset: a.asset.into(),
            sha256: sha256_hex(a.bytes),
            size: a.bytes.len() as u64,
            cert_sha256: a.cert_sha256.into(),
        });
    }
    if input.apps.len() != APP_FLAVORS.len() {
        return Err(format!(
            "unknown APK flavour among {} APKs",
            input.apps.len()
        ));
    }
    if app[0].cert_sha256 != app[1].cert_sha256 || app[0].version_code != app[1].version_code {
        return Err("full and live APKs differ in signer or versionCode".into());
    }

    let idx = Index {
        format: INDEX_FORMAT,
        tag: input.tag,
        version,
        published_at: input.published_at,
        app,
        camera,
        addons,
    };
    let mut s = serde_json::to_string(&idx).map_err(|e| e.to_string())?;
    s.push('\n');
    Ok(s)
}
