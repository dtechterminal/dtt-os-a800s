//! Verify, install, boot check and confirm: the updater's state machine.
//!
//! Anti-rollback: a package is accepted only if `counter` is above the camera's
//! current counter and not below its floor. The current counter is the highest of
//! the running image's `release.json`, the state file and the environment
//! (`dtt_counter`); the floor is the highest of the state file and `dtt_floor`.
//! Once a release is confirmed, the floor rises to its `min_counter`, so a release
//! that fixes a security hole sets `min_counter = counter` and nothing older can be
//! installed again. A release that only adds features keeps `min_counter` lower,
//! and the old slot stays a valid fallback.
//!
//! An add-on package ([`Updater::is_addon`]) is not a release: it belongs to one, and is
//! accepted only while exactly that release runs. So an add-on is as old or as new as the
//! firmware, an old one cannot be brought back, and it changes neither counter nor floor.
//!
//! Power-cut safety, slot install: write the inactive slot → read it back and
//! hash it → save `pending` → one environment write arms the trial. A cut before
//! the environment write changes nothing that boots. Service install: write
//! `<name>.new`, fsync, keep the old one as `<name>.prev`, rename.

use std::io::{Read, Seek, Write};
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::control::ServiceControl;
use crate::delta;
use crate::env::{BootEnv, EnvVars};
use crate::error::{Code, Result, UpdateError, err};
use crate::flash::Flash;
use crate::guard;
use crate::keys::Keyring;
use crate::layout::Layout;
use crate::manifest::{Compression, Manifest, PRODUCT, SLOT_COMPONENT, Scope};
use crate::package::Package;
use crate::slots::{self, BootStatus, Slot};
use crate::state::{Pending, ReleaseInfo, ServiceRecord, State, StateStore};

pub struct Updater<'a> {
    pub layout: Layout,
    pub keyring: Keyring,
    pub flash: &'a mut dyn Flash,
    pub env: &'a mut dyn BootEnv,
    pub state: &'a mut dyn StateStore,
    pub services: &'a mut dyn ServiceControl,
    /// The running image's `release.json`.
    pub release: ReleaseInfo,
    /// The running kernel's command line.
    pub cmdline: String,
    pub max_window: u64,
}

#[derive(Debug)]
pub struct Verified {
    pub package: Package,
    pub current_counter: u64,
    pub floor: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Service components installed and healthy.
    Restarted(Vec<String>),
    /// Slot written and trial armed: reboot to try it.
    RebootRequired(Slot),
}

#[derive(Debug, PartialEq, Eq)]
pub enum BootReport {
    /// Normal boot of the confirmed slot.
    Normal,
    /// Not using our boot script yet (stock `bootcmd`).
    NotArmed,
    /// Booted a slot on trial: confirm it once healthy, or reboot.
    Trial(Slot),
    /// A pending slot install did not come up; U-Boot fell back.
    RolledBack { failed_slot: Slot, version: String },
    /// Slot A was installed from the SD card since the updater last looked (`PackTime`
    /// changed): the SD script reset the boot slots to it (tools/fwpack `bootenv`; armed with
    /// the default image, not armed with `--boot-env stock`). A pending install, the
    /// recorded version and slot A's service overrides were dropped.
    SdInstall { armed: bool },
}

fn parse_u64(env: &EnvVars, k: &str) -> u64 {
    env.get(k).and_then(|v| v.parse().ok()).unwrap_or(0)
}

impl Updater<'_> {
    /// (current counter, floor, environment, state).
    pub fn counters(&mut self) -> Result<(u64, u64, EnvVars, State)> {
        let env = self.env.load()?;
        let st = self.state.load()?;
        let counter = self
            .release
            .counter
            .max(st.counter)
            .max(parse_u64(&env, "dtt_counter"));
        let floor = st.floor.max(parse_u64(&env, "dtt_floor"));
        Ok((counter, floor, env, st))
    }

    pub fn boot_status(&mut self) -> Result<BootStatus> {
        let env = self.env.load()?;
        Ok(BootStatus::read(&env, &self.cmdline))
    }

    /// Everything API.md §11 "Completion" checks, plus delta bases and space.
    pub fn verify<R: Read + Seek>(&mut self, r: &mut R) -> Result<Verified> {
        let package = Package::open(r, &self.keyring)?;
        let m = &package.manifest;
        if m.product != PRODUCT {
            return err(Code::WrongProduct, format!("product {:?}", m.product));
        }
        if !m.hardware.contains(&self.layout.hardware) {
            return err(
                Code::WrongProduct,
                format!("not for hardware {}", self.layout.hardware),
            );
        }
        let (current, floor, env, st) = self.counters()?;
        let addon = self.is_addon(m)?;
        if addon {
            if m.counter != self.release.counter || m.version != self.release.version {
                return err(
                    Code::WrongRelease,
                    format!(
                        "the add-on is for {} ({}), the camera runs {} ({})",
                        m.version, m.counter, self.release.version, self.release.counter
                    ),
                );
            }
        } else if m.counter <= current {
            return err(
                Code::Rollback,
                format!("counter {} is not above the installed {current}", m.counter),
            );
        }
        if !addon && m.counter < floor {
            return err(
                Code::Rollback,
                format!("counter {} is below the floor {floor}", m.counter),
            );
        }
        let status = BootStatus::read(&env, &self.cmdline);
        if status.in_trial() || st.pending.is_some() && status.trial.is_some() {
            return err(
                Code::Busy,
                "a trial boot is pending; confirm or let it fall back first",
            );
        }
        self.check_components(m, &status)?;
        package.check_payloads(r)?;
        for c in &m.components {
            if let Some(d) = &c.delta {
                let base = self.delta_base(&c.name, &status, &env)?;
                if crate::hex(&Sha256::digest(&base)) != d.from_sha256 {
                    return err(
                        Code::DeltaBase,
                        format!("{}: delta base is not what is installed", c.name),
                    );
                }
            }
        }
        Ok(Verified {
            package,
            current_counter: current,
            floor,
        })
    }

    /// Whether `m` is an add-on's package; one that mixes add-ons with anything else is refused.
    pub fn is_addon(&self, m: &Manifest) -> Result<bool> {
        let n = m
            .components
            .iter()
            .filter(|c| self.layout.pkg.addons.contains(&c.name))
            .count();
        if n > 0 && n != m.components.len() {
            return err(Code::BadManifest, "an add-on comes in a package of its own");
        }
        Ok(n > 0)
    }

    /// The installed add-ons and the version of each.
    pub fn addons(&mut self) -> Result<Vec<(String, String)>> {
        let slot = self.boot_status()?.running;
        let st = self.state.load()?;
        Ok(self
            .layout
            .pkg
            .addons
            .iter()
            .filter(|a| self.pkg_bin_dir(slot).join(a).is_file())
            .map(|a| {
                let v = st.services.get(a).map(|r| r.version.clone());
                (a.clone(), v.unwrap_or_default())
            })
            .collect())
    }

    /// Stops and removes an add-on; one that is not there is no error.
    pub fn remove_addon(&mut self, name: &str) -> Result<()> {
        if !self.layout.pkg.addons.iter().any(|a| a == name) {
            return err(Code::BadManifest, format!("no such add-on: {name:?}"));
        }
        let slot = self.boot_status()?.running;
        let dir = self.pkg_bin_dir(slot);
        match std::fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        sync_dir(&dir);
        self.services.stop(name)?;
        let mut st = self.state.load()?;
        if st.services.remove(name).is_some() {
            self.state.save(&st)?;
        }
        Ok(())
    }

    fn check_components(&self, m: &Manifest, status: &BootStatus) -> Result<()> {
        let has_slot = m.components.iter().any(|c| c.name == SLOT_COMPONENT);
        if has_slot && m.components.len() != 1 {
            return err(
                Code::BadManifest,
                "a slot release carries the slot image only",
            );
        }
        for c in &m.components {
            if c.name == SLOT_COMPONENT {
                if !status.armed {
                    return err(
                        Code::NotArmed,
                        "our boot script is not installed (dtt-updater arm)",
                    );
                }
                let target = self.layout.slot(status.running.other());
                if c.size_bytes > target.max_bytes {
                    return err(
                        Code::NoSpace,
                        format!("slot image {} > {} bytes", c.size_bytes, target.max_bytes),
                    );
                }
            } else if self.layout.pkg.components.contains(&c.name)
                || self.layout.pkg.addons.contains(&c.name)
            {
                if c.scope != Scope::Service {
                    return err(
                        Code::BadManifest,
                        format!("{}: service components have scope service", c.name),
                    );
                }
                if c.size_bytes > self.layout.pkg.max_bytes {
                    return err(Code::NoSpace, format!("{}: too large", c.name));
                }
            } else {
                return err(Code::BadManifest, format!("unknown component {:?}", c.name));
            }
        }
        Ok(())
    }

    /// The content a delta for `name` was made against.
    fn delta_base(&mut self, name: &str, status: &BootStatus, env: &EnvVars) -> Result<Vec<u8>> {
        if name == SLOT_COMPONENT {
            let slot = status.running;
            let len = env
                .get(&format!("dtt_len_{}", slot.letter()))
                .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                .ok_or_else(|| UpdateError::new(Code::DeltaBase, "running slot length unknown"))?;
            let part = self.flash.find(&self.layout.slot(slot).partition)?;
            let mut base = Vec::with_capacity(len as usize);
            self.flash.read_image(&part, len, &mut base)?;
            Ok(base)
        } else {
            Ok(std::fs::read(self.service_binary(name, status.running))?)
        }
    }

    fn pkg_bin_dir(&self, slot: Slot) -> PathBuf {
        self.layout.pkg.dir.join(slot.letter()).join("bin")
    }

    /// Removes the service overrides of `slot`; none there is fine.
    fn clear_overrides(&self, slot: Slot) -> Result<()> {
        let dir = self.pkg_bin_dir(slot);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                err(Code::Io, format!("clear {}: {e}", dir.display()))
            }
            _ => Ok(()),
        }
    }

    /// The binary the supervisor runs for `name` in `slot`: the override if one is
    /// installed, else the image's own.
    pub fn service_binary(&self, name: &str, slot: Slot) -> PathBuf {
        let o = self.pkg_bin_dir(slot).join(name);
        if o.exists() {
            o
        } else {
            self.layout.pkg.builtin_dir.join(name)
        }
    }

    /// Verifies again (the file may have changed since `verify`), then installs.
    pub fn install<R: Read + Seek>(
        &mut self,
        r: &mut R,
        progress: &mut dyn FnMut(&str, u8),
    ) -> Result<Outcome> {
        progress("verifying", 0);
        let v = self.verify(r)?;
        let status = self.boot_status()?;
        let env = self.env.load()?;
        let m = v.package.manifest.clone();
        let n = m.components.len();
        let mut restarted = Vec::new();
        for (i, c) in m.components.iter().enumerate() {
            progress("installing", (i * 100 / n) as u8);
            // Decode fully in memory and check the content hash before any write.
            let base = match &c.delta {
                Some(_) => Some(self.delta_base(&c.name, &status, &env)?),
                None => None,
            };
            let mut payload = v.package.payload(r, i)?;
            let mut content = Vec::with_capacity(c.size_bytes as usize);
            match c.compression {
                Compression::None => {
                    payload.read_to_end(&mut content)?;
                }
                Compression::Zstd => {
                    delta::decode_zstd(
                        &mut payload,
                        base,
                        &mut content,
                        c.size_bytes,
                        self.max_window,
                    )?;
                }
            }
            if content.len() as u64 != c.size_bytes
                || crate::hex(&Sha256::digest(&content)) != c.sha256
            {
                return err(Code::BadHash, format!("{}: content hash mismatch", c.name));
            }
            if c.name == SLOT_COMPONENT {
                let target = status.running.other();
                let packtime = env.get("PackTime").cloned().unwrap_or_default();
                self.install_slot(target, &content, &m, packtime, &env)?;
                progress("restarting", 100);
                return Ok(Outcome::RebootRequired(target));
            }
            self.install_service(&c.name, &content, &m, status.running)?;
            restarted.push(c.name.clone());
        }
        if self.is_addon(&m)? {
            progress("idle", 100);
            return Ok(Outcome::Restarted(restarted));
        }
        let mut st = self.state.load()?;
        st.counter = st.counter.max(m.counter);
        st.floor = st.floor.max(m.min_counter);
        st.version = m.version.clone();
        st.last_error = None;
        self.state.save(&st)?;
        progress("idle", 100);
        Ok(Outcome::Restarted(restarted))
    }

    fn install_slot(
        &mut self,
        target: Slot,
        content: &[u8],
        m: &Manifest,
        packtime: String,
        env: &EnvVars,
    ) -> Result<()> {
        let cfg = self.layout.slot(target).clone();
        // The trial's variables first: a kernel command line that would not fit fails here,
        // before the slot is erased.
        let trial = slots::trial_changes(&self.layout, env, target, content.len() as u64)?;
        let info = self.flash.find(&cfg.partition)?;
        let part = guard::check_writable(&info, &self.layout.writable_partitions())?;
        let len = content.len() as u64;
        if len > cfg.max_bytes || len > info.size {
            return err(Code::NoSpace, "slot image too large");
        }
        // Overrides installed for the old content of this slot must not apply to the new image:
        // one that cannot be removed stops the install here, before the slot is erased.
        self.clear_overrides(target)?;
        self.flash.write_image(&part, &mut &content[..], len)?;
        let mut back = Vec::with_capacity(content.len());
        self.flash.read_image(&info, len, &mut back)?;
        if back != content {
            return err(Code::Io, "slot read-back differs from what was written");
        }
        let mut st = self.state.load()?;
        st.pending = Some(Pending {
            slot: target.letter().into(),
            version: m.version.clone(),
            counter: m.counter,
            min_counter: m.min_counter,
            sha256: crate::hex(&Sha256::digest(content)),
            size_bytes: len,
        });
        // The pending install belongs to this SD install of slot A (boot_check).
        st.packtime = packtime;
        self.state.save(&st)?;
        self.env.apply(&trial)
    }

    fn install_service(
        &mut self,
        name: &str,
        content: &[u8],
        m: &Manifest,
        running: Slot,
    ) -> Result<()> {
        let dir = self.pkg_bin_dir(running);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(name);
        let new = dir.join(format!("{name}.new"));
        let prev = dir.join(format!("{name}.prev"));
        let written = (|| -> Result<()> {
            let mut f = std::fs::File::create(&new)?;
            f.write_all(content)?;
            f.sync_all()?;
            set_executable(&new)
        })();
        if let Err(e) = written {
            // A full /data: nothing of the attempt stays on it.
            let _ = std::fs::remove_file(&new);
            return Err(e);
        }
        let had_override = path.exists();
        if had_override {
            std::fs::rename(&path, &prev)?;
        }
        std::fs::rename(&new, &path)?;
        sync_dir(&dir);
        self.services.restart(name)?;
        if self
            .services
            .wait_healthy(name, self.layout.pkg.health_window_s)?
        {
            let mut st = self.state.load()?;
            st.services.insert(
                name.into(),
                ServiceRecord {
                    slot: running.letter().into(),
                    sha256: crate::hex(&Sha256::digest(content)),
                    version: m.version.clone(),
                },
            );
            self.state.save(&st)?;
            let _ = std::fs::remove_file(&prev);
            return Ok(());
        }
        // Roll back to what ran before: the previous override, or the image's own binary.
        if had_override {
            std::fs::rename(&prev, &path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
        sync_dir(&dir);
        if had_override || !self.layout.pkg.addons.iter().any(|a| a == name) {
            self.services.restart(name)?;
        } else {
            // An add-on that never worked leaves nothing to run.
            self.services.stop(name)?;
        }
        let mut st = self.state.load()?;
        st.last_error = Some(Code::Unhealthy.as_str().into());
        self.state.save(&st)?;
        err(
            Code::Unhealthy,
            format!("{name} did not stay up; previous version restored"),
        )
    }

    /// Run once per boot, before services are judged.
    pub fn boot_check(&mut self) -> Result<BootReport> {
        let env = self.env.load()?;
        let status = BootStatus::read(&env, &self.cmdline);
        let mut st = self.state.load()?;
        if self.sd_install_seen(&env, &mut st)? {
            return Ok(BootReport::SdInstall {
                armed: status.armed,
            });
        }
        if !status.armed {
            return Ok(BootReport::NotArmed);
        }
        if status.in_trial() {
            return Ok(BootReport::Trial(status.running));
        }
        let Some(p) = st.pending.clone() else {
            return Ok(BootReport::Normal);
        };
        if p.slot != status.running.letter() {
            if status
                .trial
                .is_some_and(|(s, n)| s.letter() == p.slot && n == self.layout.boot.tries)
            {
                // Every try is left: U-Boot takes one before it boots the slot, so the camera
                // has not rebooted since the install (the updater restarted). The trial is on.
                return Ok(BootReport::Normal);
            }
            // The trial slot is not running and not confirmed: it failed.
            st.pending = None;
            st.last_error = Some("rolled_back".into());
            self.state.save(&st)?;
            if status.trial.is_some() {
                // bootm refused the image: tries left but pointless. One write.
                self.env.apply(&[("dtt_try".into(), None)])?;
            }
            return Ok(BootReport::RolledBack {
                failed_slot: Slot::parse(&p.slot).unwrap_or(status.running.other()),
                version: p.version,
            });
        }
        // The pending slot runs confirmed: the state was not saved after confirm()'s
        // environment write (a power cut, a full /data). Finish it, if the running image is the
        // one that was pending: an SD reinstall that kept its PackTime leaves another one here.
        if p.counter == self.release.counter {
            let (counter, floor) = (st.counter, st.floor.max(p.min_counter));
            self.set_confirmed(&mut st, status.running, counter, floor);
            if let Err(e) = self.state.save(&st) {
                // The next boot tries again; updates must work meanwhile.
                eprintln!("dtt-updater: finish the confirm: {}", e.message);
            }
        }
        Ok(BootReport::Normal)
    }

    /// Whether slot A was installed from the SD card since the state was last saved: only
    /// the SD script changes `PackTime`. It rewrote slot A and reset the boot slots to it
    /// (`dtt_slot=a`, no `dtt_try`; tools/fwpack `bootenv`), so what the state says about the
    /// slots no longer holds: drops the pending install (its slot was erased or never boots),
    /// the recorded version (the running image's `release.json` is the truth again), the last
    /// error and slot A's service overrides (they were for the old image). The counter and
    /// floor stay: anti-rollback does not go back with an SD install. Records `PackTime`.
    fn sd_install_seen(&mut self, env: &EnvVars, st: &mut State) -> Result<bool> {
        let packtime = env.get("PackTime").cloned().unwrap_or_default();
        if st.packtime == packtime {
            return Ok(false);
        }
        // Nothing recorded yet (a state from before this field, or a new /data): record only.
        let reset = !st.packtime.is_empty();
        if reset {
            st.pending = None;
            st.version.clear();
            st.last_error = None;
            st.services.retain(|_, r| r.slot != Slot::A.letter());
            // Only logged: failing here would also keep a trial from being confirmed.
            if let Err(e) = self.clear_overrides(Slot::A) {
                eprintln!("dtt-updater: {}", e.message);
            }
        }
        st.packtime = packtime;
        self.state.save(st)?;
        Ok(reset)
    }

    /// Confirms a trial boot (one environment write). Call when every critical
    /// service is healthy. No-op outside a trial.
    pub fn confirm(&mut self) -> Result<bool> {
        let (_, floor, env, mut st) = self.counters()?;
        let status = BootStatus::read(&env, &self.cmdline);
        if !status.in_trial() {
            return Ok(false);
        }
        // The new image's own release.json carries its counter; the pending record
        // (if /data survived) carries min_counter.
        let pending = st
            .pending
            .as_ref()
            .filter(|p| p.slot == status.running.letter());
        let counter = self.release.counter.max(st.counter);
        let new_floor = floor.max(pending.map_or(0, |p| p.min_counter));
        self.env
            .apply(&slots::confirm_changes(status.running, counter, new_floor))?;
        self.set_confirmed(&mut st, status.running, counter, new_floor);
        self.state.save(&st)?;
        Ok(true)
    }

    /// The state once the running image, in `slot`, is the confirmed one.
    fn set_confirmed(&self, st: &mut State, slot: Slot, counter: u64, floor: u64) {
        st.pending = None;
        st.counter = counter.max(self.release.counter);
        st.floor = floor;
        st.version = self.release.version.clone();
        st.last_error = None;
        // Overrides recorded for the other slot no longer run.
        st.services.retain(|_, r| r.slot == slot.letter());
    }

    /// First switch from the stock `bootcmd` to ours. Slot A is the running image;
    /// its length and SHA-256 come from the installer (os/README.md).
    ///
    /// On a camera that is armed already (an SD install arms it, tools/fwpack `bootenv`) it
    /// checks the same: slot A holds that image, and every variable `arm` writes has its
    /// value. Only variables that differ are written (one write, none if all match). Returns
    /// their names.
    pub fn arm(
        &mut self,
        slot_a_len: u64,
        slot_a_sha256: &str,
        mtdparts: Option<&str>,
        extra: &str,
    ) -> Result<Vec<String>> {
        let env = self.env.load()?;
        let status = BootStatus::read(&env, &self.cmdline);
        if status.running != Slot::A {
            return err(Code::NotArmed, "arm only from slot A");
        }
        if status.armed && (status.confirmed != Slot::A || status.trial.is_some()) {
            return err(
                Code::Busy,
                "slot B is confirmed or a trial is pending: arm only on a confirmed slot A",
            );
        }
        let a = self.layout.slot(Slot::A).clone();
        if slot_a_len == 0 || slot_a_len > a.max_bytes {
            return err(Code::NoSpace, "slot A length out of range");
        }
        let info = self.flash.find(&a.partition)?;
        let mut img = Vec::with_capacity(slot_a_len as usize);
        self.flash.read_image(&info, slot_a_len, &mut img)?;
        if crate::hex(&Sha256::digest(&img)) != slot_a_sha256 {
            return err(
                Code::BadHash,
                "slot A content does not match the given SHA-256",
            );
        }
        let changes: Vec<_> = slots::arm_changes(&self.layout, &env, slot_a_len, mtdparts, extra)?
            .into_iter()
            .filter(|(k, v)| env.get(k) != v.as_ref())
            .collect();
        if !changes.is_empty() {
            self.env.apply(&changes)?;
        }
        Ok(changes.into_iter().map(|(k, _)| k).collect())
    }
}

#[cfg(unix)]
fn set_executable(p: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn sync_dir(dir: &std::path::Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}
