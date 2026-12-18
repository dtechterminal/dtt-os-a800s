//! The stock kernel's NAND write protection (`/dev/apk_nand_protect`).
//!
//! The stock 2.2.31ww kernel has the driver built in. Our `bringup.sh`, generated
//! from stock `demo.sh` (tools/fwpack), turns protection on at boot with
//! `echo 2 > /dev/apk_nand_protect`, and we keep it on. Stock cardv and zkgui
//! lower and raise it around their own flash writes. The values they use are
//! `0`, `2`, `8`, `d` and `e`, and what each one covers is not documented.
//!
//! The updater does the same around each of its own raw writes (a slot image,
//! the U-Boot environment). It writes [`OFF`] before the write and
//! [`ON`], the boot value, afterwards. That happens on every path, including
//! errors and panics. Assumptions still to be confirmed on the camera:
//! - `0` lowers protection enough for the slot and ENV partitions. If not, the
//!   slot write or its read-back fails and the install stops before anything is
//!   armed, so the running slot is untouched.
//! - Restoring `2` rather than the previous value is right. The driver may not
//!   report its state. `bringup.sh` sets `2` again on every boot either way.
//!
//! Known race: cardv or zkgui can raise protection again in the middle of our
//! write. The read-back after a slot write catches that.

use std::io::Write;
use std::path::PathBuf;

use crate::error::{Code, Result, UpdateError};

/// Written before our write, as `echo 0`.
pub const OFF: &str = "0\n";
/// Written afterwards: the value `bringup.sh` sets at boot, as `echo 2`.
pub const ON: &str = "2\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NandProtect {
    /// The control device. If it does not exist (a kernel without the driver, or
    /// the host), there is no protection to lower and writes go ahead unchanged.
    pub device: PathBuf,
}

impl Default for NandProtect {
    fn default() -> Self {
        NandProtect {
            device: "/dev/apk_nand_protect".into(),
        }
    }
}

impl NandProtect {
    /// Runs `write` with protection lowered, then raises it again whatever
    /// `write` returned. A failure to raise it is logged, not returned, because
    /// `write` has already happened and the next boot raises it anyway.
    pub fn unlocked<T>(&self, write: impl FnOnce() -> Result<T>) -> Result<T> {
        let guard = self.lower()?;
        let r = write();
        if let Some(g) = guard {
            g.raise();
        }
        r
    }

    fn lower(&self) -> Result<Option<Raised<'_>>> {
        match self.set(OFF) {
            Ok(()) => Ok(Some(Raised {
                p: self,
                done: false,
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(UpdateError::new(
                Code::Io,
                format!(
                    "could not lower NAND write protection ({}): {e}",
                    self.device.display()
                ),
            )),
        }
    }

    fn set(&self, value: &str) -> std::io::Result<()> {
        // Never create it: a missing device means no driver.
        let mut f = std::fs::OpenOptions::new().write(true).open(&self.device)?;
        f.write_all(value.as_bytes())
    }
}

/// Raises protection again when dropped, so a panic in the write cannot leave
/// it lowered.
struct Raised<'a> {
    p: &'a NandProtect,
    done: bool,
}

impl Raised<'_> {
    fn raise(mut self) {
        self.done = true;
        if let Err(e) = self.p.set(ON) {
            eprintln!(
                "dtt-updater: could not raise NAND write protection again ({}): {e}; \
                 bringup.sh sets it on the next boot",
                self.p.device.display()
            );
        }
    }
}

impl Drop for Raised<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.p.set(ON);
        }
    }
}
