//! Firmware upload staging.
//!
//! Firmware images for the A800S are SigmaStar SD-upgrade images that start
//! with an update script header ("#PackTime <date>,spinand"). The camera's
//! bootloader flashes /mnt/mmc/FW_DR2800.bin on the next boot; the vendor CGI
//! stages the upload as .FW_DR2800.bin and renames it when complete.

use std::io::{Read, Write as _};
use std::path::Path;

use crate::sys::{go_errno, path_err, sd_free_bytes, sync};

pub const FW_NAME: &str = "FW_DR2800.bin";
pub const FW_MIN_SIZE: u64 = 4 << 20;
pub const FW_MAX_SIZE: u64 = 96 << 20;

pub fn validate_firmware_header(h: &[u8]) -> Result<(), String> {
    if !h.starts_with(b"#PackTime ") {
        return Err("not an A800S firmware image (missing #PackTime header)".into());
    }
    let first = h.iter().position(|&c| c == b'\n').map(|nl| &h[..nl]);
    if !first.is_some_and(|l| l.windows(7).any(|w| w == b"spinand")) {
        return Err("unexpected firmware header".into());
    }
    if !h.windows(17).any(|w| w == b"# File Partition:") {
        return Err("firmware image has no partition script".into());
    }
    Ok(())
}

/// Reads until `buf` is full or EOF (io.ReadFull without the short-read error).
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize, String> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(n)
}

/// Streams an uploaded image to the SD card, validates it and moves it into
/// place (staging file, fsync, rename, sync). `size` is the Content-Length,
/// or `None` when unknown. Returns the PackTime line.
pub fn stage_firmware(sd: &Path, r: &mut impl Read, size: Option<u64>) -> Result<String, String> {
    if let Some(size) = size
        && size > 0
    {
        if !(FW_MIN_SIZE..=FW_MAX_SIZE).contains(&size) {
            return Err(format!("unexpected firmware size {size} bytes"));
        }
        if let Ok((free, _)) = sd_free_bytes(sd)
            && free < size + (16 << 20)
        {
            return Err("not enough free space on the SD card".into());
        }
    }
    let mut head = vec![0u8; 4096];
    let n = read_full(r, &mut head)?;
    if n == 0 {
        return Err("EOF".into());
    }
    head.truncate(n);
    validate_firmware_header(&head)?;
    let tmp = sd.join(format!(".{FW_NAME}"));
    let mut f = std::fs::File::create(&tmp).map_err(|e| path_err("open", &tmp, &e))?;
    let mut written = head.len() as u64;
    let mut res = f.write_all(&head).map_err(|e| path_err("write", &tmp, &e));
    if res.is_ok() {
        let mut buf = vec![0u8; 64 << 10];
        let mut left = FW_MAX_SIZE;
        while left > 0 {
            let want = buf.len().min(left as usize);
            let k = match r.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(k) => k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    res = Err(e.to_string());
                    break;
                }
            };
            if let Err(e) = f.write_all(&buf[..k]) {
                res = Err(path_err("write", &tmp, &e));
                break;
            }
            written += k as u64;
            left -= k as u64;
        }
    }
    if res.is_ok() {
        res = f.sync_all().map_err(|e| path_err("sync", &tmp, &e));
    }
    drop(f);
    if res.is_ok() && (written < FW_MIN_SIZE || size.is_some_and(|s| s > 0 && written != s)) {
        res = Err(format!("upload incomplete ({written} bytes)"));
    }
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let dst = sd.join(FW_NAME);
    if let Err(e) = std::fs::rename(&tmp, &dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "rename {} {}: {}",
            tmp.display(),
            dst.display(),
            go_errno(&e)
        ));
    }
    sync();
    let line = match head.iter().position(|&c| c == b'\n') {
        Some(i) => &head[..i],
        None => &head[..],
    };
    Ok(String::from_utf8_lossy(line).into_owned())
}
