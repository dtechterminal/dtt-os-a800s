//! Incident manifests, API.md §9.3: per-fragment SHA-256 manifests of Event and marked clips,
//! signed over their exact bytes with the camera's Ed25519 device key, and their verification.
//!
//! Camera: [`ManifestBuilder`] hashes fragments as they are written, [`manifest_bytes`] lays
//! the manifest out, [`DeviceKey::sign`] signs those bytes. Phone: [`verify`] /
//! [`verify_reader`] check the signature first and stop if it fails, then the layout, each
//! fragment and the whole file.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::encoding::{b64u, hex, random_bytes, unhex_lower};
use crate::pairing::public_key_id;

/// `format` of a manifest.
pub const MANIFEST_FORMAT: &str = "dtt-incident-manifest-v1";
/// `format` of a pack index (built by the app).
pub const PACK_FORMAT: &str = "dtt-incident-pack-v1";
/// The only hash algorithm.
pub const HASH_ALG: &str = "sha256";

/// The hashed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    /// Media path, e.g. `Event/Front/EV20261218-100002-000502F.mp4`.
    pub path: String,
    /// File size.
    pub size_bytes: u64,
    /// SHA-256 of the whole file.
    pub sha256: String,
}

/// One fragment: 0 is the init segment, then one per `moof`+`mdat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fragment {
    /// Index.
    pub i: u64,
    /// Byte offset.
    pub offset: u64,
    /// Length in bytes.
    pub length: u64,
    /// SHA-256 of `file[offset..offset+length]`.
    pub sha256: String,
    /// `live` (hashed as written) or `catch_up` (re-read after the trigger).
    pub hashed: String,
    /// When it was hashed.
    pub at: String,
}

/// How a fragment was hashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hashed {
    /// As written.
    Live,
    /// Re-read once after the trigger.
    CatchUp,
}

impl Hashed {
    fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::CatchUp => "catch_up",
        }
    }
}

/// An incident manifest. Field order is the order written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// [`MANIFEST_FORMAT`].
    pub format: String,
    /// `camera_id`.
    pub camera_id: String,
    /// Key id of the signing device key.
    pub device_key_id: String,
    /// Clip id.
    pub clip_id: String,
    /// `gsensor`/`parking`/`manual`/`marked`.
    pub reason: String,
    /// The file.
    pub file: ManifestFile,
    /// [`HASH_ALG`].
    pub hash_alg: String,
    /// Camera clock was valid.
    pub time_valid: bool,
    /// Clip start.
    pub started_at: String,
    /// Clip close.
    pub closed_at: String,
    /// Fragments, in file order.
    pub fragments: Vec<Fragment>,
    /// Signing time (later than `closed_at` after a power cut).
    pub signed_at: String,
}

/// The manifest's exact bytes as recorderd writes them: JSON with one-space indentation and a
/// trailing LF (the layout of the vectors). Verification never re-serialises: it checks the
/// bytes it was given.
pub fn manifest_bytes(m: &Manifest) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    m.serialize(&mut ser).expect("manifest serialises");
    out.push(b'\n');
    out
}

/// What the manifest says about a clip, before the fragments.
#[derive(Debug, Clone)]
pub struct ManifestInfo {
    /// `camera_id`.
    pub camera_id: String,
    /// Key id of the device key that will sign.
    pub device_key_id: String,
    /// Clip id.
    pub clip_id: String,
    /// Protection reason.
    pub reason: String,
    /// Media path of the file.
    pub path: String,
    /// Camera clock valid.
    pub time_valid: bool,
    /// Clip start, RFC 3339.
    pub started_at: String,
}

/// Builds a manifest while fragments are written, keeping the whole-file hash running.
pub struct ManifestBuilder {
    info: ManifestInfo,
    fragments: Vec<Fragment>,
    offset: u64,
    whole: Sha256,
}

impl ManifestBuilder {
    /// Starts a manifest for one file.
    pub fn new(info: ManifestInfo) -> Self {
        Self {
            info,
            fragments: Vec::new(),
            offset: 0,
            whole: Sha256::new(),
        }
    }

    /// Adds the next fragment (file order, no gaps).
    pub fn add_fragment(&mut self, bytes: &[u8], hashed: Hashed, at: &str) {
        self.whole.update(bytes);
        let len = bytes.len() as u64;
        self.fragments.push(Fragment {
            i: self.fragments.len() as u64,
            offset: self.offset,
            length: len,
            sha256: hex(&Sha256::digest(bytes)),
            hashed: hashed.as_str().to_owned(),
            at: at.to_owned(),
        });
        self.offset += len;
    }

    /// Finishes the manifest when the clip closes.
    pub fn finish(self, closed_at: &str, signed_at: &str) -> Manifest {
        Manifest {
            format: MANIFEST_FORMAT.to_owned(),
            camera_id: self.info.camera_id,
            device_key_id: self.info.device_key_id,
            clip_id: self.info.clip_id,
            reason: self.info.reason,
            file: ManifestFile {
                path: self.info.path,
                size_bytes: self.offset,
                sha256: hex(&self.whole.finalize()),
            },
            hash_alg: HASH_ALG.to_owned(),
            time_valid: self.info.time_valid,
            started_at: self.info.started_at,
            closed_at: closed_at.to_owned(),
            fragments: self.fragments,
            signed_at: signed_at.to_owned(),
        }
    }
}

/// The camera's Ed25519 device key. Generated at first boot, kept in `/data`, never exported.
pub struct DeviceKey(SigningKey);

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceKey({})", self.key_id())
    }
}

impl DeviceKey {
    /// A new random key.
    pub fn generate() -> Self {
        Self::from_seed(&Zeroizing::new(random_bytes::<32>()))
    }

    /// The key from its 32-byte seed (as stored in `/data`).
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(SigningKey::from_bytes(seed))
    }

    /// The seed, for storage in `/data` (mode 0600).
    pub fn seed(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.0.to_bytes())
    }

    /// The public key (sent in the pairing bundle).
    pub fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    /// Key id: first 8 bytes of SHA-256(public key), hex.
    pub fn key_id(&self) -> String {
        public_key_id(&self.public_key())
    }

    /// Signs exact bytes (a manifest).
    pub fn sign(&self, bytes: &[u8]) -> [u8; 64] {
        self.0.sign(bytes).to_bytes()
    }
}

/// `GET /api/v1/manifest/{path}` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEnvelope {
    /// Manifest bytes, base64url.
    pub manifest: String,
    /// Signature, base64url (64 bytes).
    pub signature: String,
    /// Device key id.
    pub device_key_id: String,
}

impl ManifestEnvelope {
    /// Wraps signed manifest bytes.
    pub fn new(manifest: &[u8], signature: &[u8; 64], device_key_id: &str) -> Self {
        Self {
            manifest: b64u(manifest),
            signature: b64u(signature),
            device_key_id: device_key_id.to_owned(),
        }
    }
}

/// Result of verifying one file against its manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Verification {
    /// Step 1: the manifest's key id is the expected device key's, and the Ed25519 signature
    /// over the manifest bytes verifies. If false, nothing else was checked.
    pub signature_ok: bool,
    /// Step 2a: the signed manifest parses, with a known `format` and `hash_alg`.
    pub manifest_ok: bool,
    /// Step 2b: fragments contiguous from 0 to `size_bytes`, and the file size is `size_bytes`.
    pub layout_ok: bool,
    /// Step 3: per fragment, in manifest order.
    pub fragments_ok: Vec<bool>,
    /// Step 4: size and whole-file SHA-256 match.
    pub file_ok: bool,
    /// First problem found, for display.
    pub problem: Option<String>,
}

impl Verification {
    /// True when every check passed.
    pub fn is_valid(&self) -> bool {
        self.signature_ok
            && self.manifest_ok
            && self.layout_ok
            && self.file_ok
            && self.fragments_ok.iter().all(|f| *f)
    }

    fn fail(mut self, problem: &str) -> Self {
        self.problem.get_or_insert_with(|| problem.to_owned());
        self
    }
}

/// Checks the signature (step 1) and parses the manifest (step 2a).
fn check_manifest(
    manifest: &[u8],
    signature: &[u8],
    device_key: &[u8; 32],
) -> Result<Manifest, Verification> {
    let v = Verification::default();
    let Ok(sig) = <[u8; 64]>::try_from(signature) else {
        return Err(v.fail("signature is not 64 bytes"));
    };
    let Ok(vk) = VerifyingKey::from_bytes(device_key) else {
        return Err(v.fail("device key is not a valid Ed25519 key"));
    };
    if vk
        .verify_strict(manifest, &Signature::from_bytes(&sig))
        .is_err()
    {
        return Err(v.fail("signature does not verify"));
    }
    let parsed: Result<Manifest, _> = serde_json::from_slice(manifest);
    let v = Verification {
        signature_ok: true,
        ..v
    };
    let m = match parsed {
        Ok(m) => m,
        Err(_) => {
            // A signed manifest that does not parse: the key id cannot be compared either.
            return Err(v.fail("manifest does not parse"));
        }
    };
    if m.device_key_id != public_key_id(device_key) {
        return Err(Verification {
            signature_ok: false,
            ..v
        }
        .fail("device_key_id does not match the device key"));
    }
    if m.format != MANIFEST_FORMAT || m.hash_alg != HASH_ALG {
        return Err(v.fail("unknown format or hash_alg"));
    }
    if m.fragments
        .iter()
        .any(|f| unhex_lower::<32>(&f.sha256).is_none())
        || unhex_lower::<32>(&m.file.sha256).is_none()
    {
        return Err(v.fail("malformed sha256 value"));
    }
    Ok(m)
}

fn contiguous(m: &Manifest) -> bool {
    let mut next = 0u64;
    for f in &m.fragments {
        if f.offset != next {
            return false;
        }
        match next.checked_add(f.length) {
            Some(n) => next = n,
            None => return false,
        }
    }
    next == m.file.size_bytes
}

/// Reads up to `len` bytes into `hashers`; returns the bytes read.
fn feed(r: &mut impl Read, mut len: u64, hashers: &mut [&mut Sha256]) -> io::Result<u64> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0;
    while len > 0 {
        let want = buf.len().min(usize::try_from(len).unwrap_or(usize::MAX));
        let n = match r.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for h in hashers.iter_mut() {
            h.update(&buf[..n]);
        }
        total += n as u64;
        len -= n as u64;
    }
    Ok(total)
}

fn matches_hex(h: Sha256, expected: &str) -> bool {
    hex(&h.finalize()) == expected
}

/// Verifies a file (any `Read + Seek`, e.g. a `File`) against signed manifest bytes, with the
/// device public key received at pairing. One pass when the layout is contiguous.
pub fn verify_reader<R: Read + Seek>(
    manifest: &[u8],
    signature: &[u8],
    device_key: &[u8; 32],
    mut file: R,
) -> io::Result<Verification> {
    let m = match check_manifest(manifest, signature, device_key) {
        Ok(m) => m,
        Err(v) => return Ok(v),
    };
    let mut v = Verification {
        signature_ok: true,
        manifest_ok: true,
        ..Verification::default()
    };
    let size = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    let layout = contiguous(&m);
    v.layout_ok = layout && size == m.file.size_bytes;
    if !layout {
        v = v.fail("fragments are not contiguous from 0 to size_bytes");
    } else if size != m.file.size_bytes {
        v = v.fail("file size differs from size_bytes");
    }
    let mut whole = Sha256::new();
    if layout {
        for f in &m.fragments {
            let mut h = Sha256::new();
            let n = feed(&mut file, f.length, &mut [&mut h, &mut whole])?;
            v.fragments_ok
                .push(n == f.length && matches_hex(h, &f.sha256));
        }
        feed(&mut file, u64::MAX, &mut [&mut whole])?;
    } else {
        for f in &m.fragments {
            let mut h = Sha256::new();
            file.seek(SeekFrom::Start(f.offset))?;
            let n = feed(&mut file, f.length, &mut [&mut h])?;
            v.fragments_ok
                .push(n == f.length && matches_hex(h, &f.sha256));
        }
        file.seek(SeekFrom::Start(0))?;
        feed(&mut file, u64::MAX, &mut [&mut whole])?;
    }
    if let Some(bad) = v.fragments_ok.iter().position(|ok| !ok) {
        v = v.fail(&format!("fragment {bad} does not match"));
    }
    v.file_ok = size == m.file.size_bytes && matches_hex(whole, &m.file.sha256);
    if !v.file_ok {
        v = v.fail("whole-file hash does not match");
    }
    Ok(v)
}

/// [`verify_reader`] over bytes in memory.
pub fn verify(
    manifest: &[u8],
    signature: &[u8],
    device_key: &[u8; 32],
    file: &[u8],
) -> Verification {
    verify_reader(manifest, signature, device_key, io::Cursor::new(file))
        .expect("reading from memory cannot fail")
}
