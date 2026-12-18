//! `dtt-update-package-v1` container: what the phone uploads (API.md §11) and
//! what `dtt-release pack` writes.
//!
//! ```text
//! offset  size  field
//! 0       8     magic "DTTUPD01"
//! 8       4     manifest length M, u32 little-endian, 1..=65536
//! 12      M     manifest bytes (JSON, exactly as signed)
//! 12+M    64    Ed25519 signature (keys::signed_message of the manifest)
//! 76+M    ...   payloads, in manifest component order, back to back,
//!               each exactly payload_size_bytes long; nothing after the last
//! ```
//!
//! The package's own SHA-256 (the upload id in the API) is not part of the
//! format; integrity comes from the signature and the per-payload hashes.

use std::io::{Read, Seek, SeekFrom, Write};

use sha2::{Digest, Sha256};

use crate::error::{Code, Result, UpdateError, err};
use crate::keys::Keyring;
use crate::manifest::{MAX_MANIFEST_BYTES, Manifest};

pub const MAGIC: &[u8; 8] = b"DTTUPD01";
pub const HEADER_LEN: u64 = 12;
pub const SIGNATURE_LEN: u64 = 64;

/// A package whose signature verified and whose manifest parsed. Payload hashes
/// are checked separately ([`Package::check_payloads`]) and again while installing.
#[derive(Debug)]
pub struct Package {
    pub manifest: Manifest,
    pub manifest_bytes: Vec<u8>,
    pub signature: [u8; 64],
    pub key_id: String,
    /// Absolute file offset of each component's payload.
    pub payload_offsets: Vec<u64>,
    pub total_len: u64,
}

impl Package {
    /// Reads the header, verifies the signature first, then parses the manifest.
    pub fn open<R: Read + Seek>(r: &mut R, keyring: &Keyring) -> Result<Package> {
        let total_len = r.seek(SeekFrom::End(0))?;
        r.seek(SeekFrom::Start(0))?;
        let mut header = [0u8; HEADER_LEN as usize];
        read_exact(r, &mut header, "header")?;
        if &header[..8] != MAGIC {
            return err(Code::BadManifest, "not a dtt-update-package-v1 file");
        }
        let mlen = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        if mlen == 0 || mlen > MAX_MANIFEST_BYTES {
            return err(Code::BadManifest, "manifest length out of range");
        }
        if (HEADER_LEN + mlen as u64 + SIGNATURE_LEN) > total_len {
            return err(Code::BadManifest, "truncated package");
        }
        let mut manifest_bytes = vec![0u8; mlen];
        read_exact(r, &mut manifest_bytes, "manifest")?;
        let mut signature = [0u8; 64];
        read_exact(r, &mut signature, "signature")?;

        // Signature before parsing: nothing unsigned reaches the JSON parser.
        let key_id = keyring.verify(&manifest_bytes, &signature)?;
        let manifest = Manifest::parse(&manifest_bytes)?;
        if manifest.release_key_id != key_id {
            return err(
                Code::BadSignature,
                "release_key_id does not name the key that signed",
            );
        }

        let mut offset = HEADER_LEN + mlen as u64 + SIGNATURE_LEN;
        let mut payload_offsets = Vec::with_capacity(manifest.components.len());
        for c in &manifest.components {
            payload_offsets.push(offset);
            offset = offset
                .checked_add(c.payload_size_bytes)
                .ok_or_else(|| UpdateError::new(Code::BadManifest, "payload sizes overflow"))?;
        }
        if offset != total_len {
            return err(
                Code::BadHash,
                format!("package is {total_len} bytes, manifest describes {offset}"),
            );
        }
        Ok(Package {
            manifest,
            manifest_bytes,
            signature,
            key_id,
            payload_offsets,
            total_len,
        })
    }

    /// A reader limited to component `i`'s payload.
    pub fn payload<'a, R: Read + Seek>(
        &self,
        r: &'a mut R,
        i: usize,
    ) -> Result<std::io::Take<&'a mut R>> {
        r.seek(SeekFrom::Start(self.payload_offsets[i]))?;
        Ok(r.take(self.manifest.components[i].payload_size_bytes))
    }

    /// Hashes every payload and compares with the manifest.
    pub fn check_payloads<R: Read + Seek>(&self, r: &mut R) -> Result<()> {
        for (i, c) in self.manifest.components.iter().enumerate() {
            let mut p = self.payload(r, i)?;
            let (n, digest) = sha256_reader(&mut p)?;
            if n != c.payload_size_bytes || crate::hex(&digest) != c.payload_sha256 {
                return err(Code::BadHash, format!("{}: payload hash mismatch", c.name));
            }
        }
        Ok(())
    }
}

/// Writes a package. `payloads` must be in manifest order with the sizes the
/// manifest states (checked).
pub fn write_package<W: Write>(
    out: &mut W,
    manifest_bytes: &[u8],
    signature: &[u8; 64],
    payloads: &[&[u8]],
) -> Result<()> {
    let m = Manifest::parse(manifest_bytes)?;
    if m.components.len() != payloads.len() {
        return err(Code::BadManifest, "payload count differs from the manifest");
    }
    for (c, p) in m.components.iter().zip(payloads) {
        if c.payload_size_bytes != p.len() as u64
            || crate::hex(&Sha256::digest(p)) != c.payload_sha256
        {
            return err(
                Code::BadHash,
                format!("{}: payload does not match the manifest", c.name),
            );
        }
    }
    out.write_all(MAGIC)?;
    out.write_all(&(manifest_bytes.len() as u32).to_le_bytes())?;
    out.write_all(manifest_bytes)?;
    out.write_all(signature)?;
    for p in payloads {
        out.write_all(p)?;
    }
    Ok(())
}

pub fn sha256_reader<R: Read + ?Sized>(r: &mut R) -> Result<(u64, [u8; 32])> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut n = 0u64;
    loop {
        let k = r.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((n, h.finalize().into()))
}

fn read_exact<R: Read>(r: &mut R, buf: &mut [u8], what: &str) -> Result<()> {
    r.read_exact(buf)
        .map_err(|_| UpdateError::new(Code::BadManifest, format!("truncated package ({what})")))
}
