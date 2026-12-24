//! Shared fixtures: a file-backed camera (flash, environment, state), test keys,
//! package building, a fake supervisor and a small U-Boot command simulator.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use dtt_updater::control::ServiceControl;
use dtt_updater::env::{EnvVars, UbootEnvFile};
use dtt_updater::error::Result;
use dtt_updater::flash::{FileFlash, FilePartition};
use dtt_updater::keys::{self, Keyring};
use dtt_updater::layout::Layout;
use dtt_updater::manifest::{Component, Compression, Delta, Manifest, Scope};
use dtt_updater::state::{FileState, ReleaseInfo};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

pub const KB: u64 = 1024;
pub const ERASE: u64 = 0x20000;

/// A directory of one test, removed when the test is done with it. Kept after a failed test.
pub struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            make_writable(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Installed packages have folders without write permission, whose files cannot be removed.
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            make_writable(&e.path());
        }
    }
}

/// A unique empty directory under the system temp dir.
pub fn tempdir(tag: &str) -> TempDir {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "dtt-updater-test-{}-{}-{}",
        std::process::id(),
        tag,
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

pub fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

pub fn keyring_for(k: &SigningKey) -> Keyring {
    Keyring::from_hex_list(&dtt_updater::hex(k.verifying_key().as_bytes())).unwrap()
}

pub fn key_id(k: &SigningKey) -> String {
    keys::key_id(k.verifying_key().as_bytes())
}

pub fn sha(b: &[u8]) -> String {
    dtt_updater::hex(&Sha256::digest(b))
}

/// The predicted A800S layout (PHASE0.md step 5), scaled down: same names and
/// order, offsets kept for the boot chain, small sizes elsewhere so tests are fast.
/// `ROOTFS_B` is the proposed slot B partition (os/README.md).
pub fn predicted_partitions() -> Vec<FilePartition> {
    let p = |name: &str, offset: u64, size: u64| FilePartition {
        name: name.into(),
        offset,
        size,
        erase_size: ERASE,
        bad_blocks: vec![],
    };
    vec![
        p("IPL0", 0x0014_0000, 0x000C_0000),
        p("IPL_CUST0", 0x0020_0000, 0x0006_0000),
        p("IPL_CUST1", 0x0026_0000, 0x0006_0000),
        p("UBOOT0", 0x002C_0000, 0x0006_0000),
        p("UBOOT1", 0x0032_0000, 0x0006_0000),
        p("ENV0", 0x0038_0000, 0x0004_0000),
        p("KERNEL", 0x003C_0000, 0x0040_0000),
        p("RECOVERY", 0x007C_0000, 0x0040_0000),
        p("rootfs", 0x00BC_0000, 0x0010_0000),
        p("KEY_CUST", 0x014C_0000, 0x000A_0000),
        p("MISC", 0x0156_0000, 0x0004_0000),
        p("customer", 0x019E_0000, 0x0004_0000),
        p("ROOTFS_B", 0x0546_0000, 0x0010_0000),
        p("UBI", 0x057E_0000, 0x0004_0000),
    ]
}

pub const LAYOUT: &str = r#"
hardware = "A800S-1"
[boot]
kernel_addr = 0x22000000
initrd_addr = 0x21000000
kernel_read = 0x240000
tries = 3
[slot.a]
partition = "rootfs"
uboot_source = "rootfs"
kernel = "KERNEL"
max_bytes = 0xC0000
[slot.b]
partition = "ROOTFS_B"
uboot_source = "0x5460000"
kernel = "RECOVERY"
max_bytes = 0xC0000
[pkg]
dir = "PKGDIR"
builtin_dir = "BINDIR"
components = ["camweb", "netd"]
addons = ["navd"]
health_window_s = 20
max_bytes = 0x400000
"#;

pub const STOCK_BOOTARGS: &str = "ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 mtdparts=nand0:stock";
/// As long as the camera's stock `bootargs` (489 bytes), token for token: the vendor
/// memory tokens are replaced by placeholders of the same length (no 70mai values, D9), the
/// partition table is the stock one.
pub const CAMERA_LENGTH_BOOTARGS: &str = "ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 vendor_00=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa vendor_01=bbbbbbbbbbbbbbbbbbbbbbbbbbbbb vendor_02=ccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc vendor_03=ddddddddddd cma=2M loglevel=3 loglevel=0 mtdparts=nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),0xA0000(KEY_CUST),0x480000(MISC),0x3E00000(customer),-(UBI)";
/// The kernel's partition table on an armed camera (updater/README.md "Arming a camera").
pub const ARMED_MTDPARTS: &str = "nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),640k(KEY_CUST),4608k(MISC),53m(customer),9m(ROOTFS_B),-(UBI)";
pub const STOCK_BOOTCMD: &str = "nand read.e 0x22000000 KERNEL 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000; nand read.e 0x22000000 RECOVERY 0x240000; bootm 0x22000000";

/// A file-backed camera.
pub struct Cam {
    pub dir: TempDir,
    pub flash: FileFlash,
    pub env: UbootEnvFile,
    pub state: FileState,
    pub services: FakeServices,
    pub layout: Layout,
    pub release: ReleaseInfo,
    pub cmdline: String,
    pub keyring: Keyring,
}

impl Cam {
    pub fn new(tag: &str, key: &SigningKey) -> Cam {
        let dir = tempdir(tag);
        let mut parts = predicted_partitions();
        // Boot chain and KEY_CUST start with recognisable content.
        let flash = FileFlash::create(&dir.join("flash"), std::mem::take(&mut parts)).unwrap();
        for (i, p) in predicted_partitions().iter().enumerate() {
            if [
                "IPL0",
                "IPL_CUST0",
                "IPL_CUST1",
                "UBOOT0",
                "UBOOT1",
                "KEY_CUST",
            ]
            .contains(&p.name.as_str())
            {
                std::fs::write(
                    dir.join("flash").join(format!("{i}.img")),
                    vec![0xA5u8; p.size as usize],
                )
                .unwrap();
            }
        }
        let mut env = UbootEnvFile::new(&dir.join("env.img"), 0x20000);
        let mut vars = EnvVars::new();
        vars.insert("bootcmd".into(), STOCK_BOOTCMD.into());
        vars.insert("bootargs".into(), STOCK_BOOTARGS.into());
        vars.insert("PackTime".into(), "20260204112820".into());
        env.write_vars(&vars).unwrap();
        env.writes = 0;
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let layout = Layout::parse(
            &LAYOUT
                .replace("PKGDIR", dir.join("pkg").to_str().unwrap())
                .replace("BINDIR", dir.join("bin").to_str().unwrap()),
        )
        .unwrap();
        Cam {
            state: FileState {
                path: dir.join("data/updater/state.json"),
            },
            flash,
            env,
            services: FakeServices::default(),
            layout,
            release: ReleaseInfo {
                product: "dtt-os-a800s".into(),
                version: "1.0.0".into(),
                counter: 10,
            },
            cmdline: "console=ttyS0 dtt.slot=a".into(),
            keyring: keyring_for(key),
            dir,
        }
    }

    pub fn updater(&mut self) -> dtt_updater::install::Updater<'_> {
        dtt_updater::install::Updater {
            layout: self.layout.clone(),
            keyring: self.keyring.clone(),
            flash: &mut self.flash,
            env: &mut self.env,
            state: &mut self.state,
            services: &mut self.services,
            release: self.release.clone(),
            cmdline: self.cmdline.clone(),
            max_window: dtt_updater::delta::DEFAULT_MAX_WINDOW,
        }
    }

    pub fn env_vars(&self) -> EnvVars {
        UbootEnvFile::decode(&std::fs::read(&self.env.path).unwrap()).unwrap()
    }

    /// Puts `img` into the slot A partition the way the SD installer would.
    pub fn put_slot_a(&mut self, img: &[u8]) {
        let i = predicted_partitions()
            .iter()
            .position(|p| p.name == "rootfs")
            .unwrap();
        let path = self.dir.join("flash").join(format!("{i}.img"));
        let mut raw = std::fs::read(&path).unwrap();
        raw[..img.len()].copy_from_slice(img);
        std::fs::write(path, raw).unwrap();
    }

    /// Hash of every protected partition, to prove they never change.
    pub fn protected_snapshot(&self) -> BTreeMap<String, String> {
        [
            "IPL0",
            "IPL_CUST0",
            "IPL_CUST1",
            "UBOOT0",
            "UBOOT1",
            "KEY_CUST",
            "ENV0",
            "KERNEL",
            "RECOVERY",
        ]
        .iter()
        .map(|n| (n.to_string(), sha(&self.flash.raw(n).unwrap())))
        .collect()
    }
}

/// Pseudo-random but deterministic content ("an image").
pub fn image(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut v = Vec::with_capacity(len);
    for i in 0..len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        // Some structure so zstd has something to find.
        v.push(if i % 7 == 0 {
            (i / 64) as u8
        } else {
            (x & 0x3f) as u8
        });
    }
    v
}

/// zstd the way dtt-release does: content size, checksum; with a base, the base is
/// a raw prefix and the window covers base + content (`--patch-from`).
pub fn zstd(data: &[u8], base: Option<&[u8]>) -> Vec<u8> {
    use zstd::zstd_safe::{CCtx, CParameter};
    let mut cctx = CCtx::create();
    cctx.set_parameter(CParameter::CompressionLevel(19))
        .unwrap();
    cctx.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
    cctx.set_parameter(CParameter::ContentSizeFlag(true))
        .unwrap();
    if let Some(b) = base {
        let span = (b.len() + data.len()).max(1024) as u64;
        let wlog = 64 - (span - 1).leading_zeros();
        cctx.set_parameter(CParameter::WindowLog(wlog.clamp(10, 27)))
            .unwrap();
        cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
        cctx.ref_prefix(b).unwrap();
    }
    cctx.set_pledged_src_size(Some(data.len() as u64)).unwrap();
    let mut out = Vec::with_capacity(zstd::zstd_safe::compress_bound(data.len()));
    cctx.compress2(&mut out, data).unwrap();
    out
}

pub struct Part {
    pub name: &'static str,
    pub scope: Scope,
    pub content: Vec<u8>,
    pub base: Option<Vec<u8>>,
    pub compress: bool,
}

pub fn slot_part(content: Vec<u8>) -> Part {
    Part {
        name: "slot",
        scope: Scope::Reboot,
        content,
        base: None,
        compress: true,
    }
}

pub fn service_part(name: &'static str, content: Vec<u8>) -> Part {
    Part {
        name,
        scope: Scope::Service,
        content,
        base: None,
        compress: true,
    }
}

pub fn manifest_for(
    key: &SigningKey,
    version: &str,
    counter: u64,
    min_counter: u64,
    parts: &[Part],
) -> (Manifest, Vec<Vec<u8>>) {
    let mut comps = Vec::new();
    let mut payloads = Vec::new();
    for p in parts {
        let payload = if p.compress {
            zstd(&p.content, p.base.as_deref())
        } else {
            p.content.clone()
        };
        comps.push(Component {
            name: p.name.into(),
            scope: p.scope,
            size_bytes: p.content.len() as u64,
            sha256: sha(&p.content),
            payload_size_bytes: payload.len() as u64,
            payload_sha256: sha(&payload),
            compression: if p.compress {
                Compression::Zstd
            } else {
                Compression::None
            },
            delta: p.base.as_ref().map(|b| Delta {
                from_sha256: sha(b),
                algo: "zstd-patch".into(),
            }),
        });
        payloads.push(payload);
    }
    let restart = if parts.iter().any(|p| p.scope == Scope::Reboot) {
        Scope::Reboot
    } else {
        Scope::Service
    };
    let m = Manifest {
        format: "dtt-update-manifest-v1".into(),
        product: "dtt-os-a800s".into(),
        hardware: vec!["A800S-1".into()],
        version: version.into(),
        counter,
        min_counter,
        created_at: "2026-12-18T12:00:00Z".into(),
        release_key_id: key_id(key),
        restart,
        components: comps,
    };
    (m, payloads)
}

pub fn sign(key: &SigningKey, manifest_bytes: &[u8]) -> [u8; 64] {
    key.sign(&keys::signed_message(manifest_bytes)).to_bytes()
}

/// A signed package file in `dir`.
pub fn package(dir: &Path, key: &SigningKey, m: &Manifest, payloads: &[Vec<u8>]) -> PathBuf {
    let mb = serde_json::to_vec(m).unwrap();
    package_raw(dir, &mb, &sign(key, &mb), payloads)
}

pub fn package_raw(dir: &Path, mb: &[u8], sig: &[u8; 64], payloads: &[Vec<u8>]) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let path = dir.join(format!("pkg{}.dttupd", N.fetch_add(1, Ordering::SeqCst)));
    let mut out = Vec::new();
    out.extend_from_slice(b"DTTUPD01");
    out.extend_from_slice(&(mb.len() as u32).to_le_bytes());
    out.extend_from_slice(mb);
    out.extend_from_slice(sig);
    for p in payloads {
        out.extend_from_slice(p);
    }
    std::fs::write(&path, out).unwrap();
    path
}

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct FakeServices {
    /// Services that do not stay up after a restart.
    pub crashing: Vec<String>,
    pub restarts: Vec<String>,
    pub stops: Vec<String>,
    pub reboots: u32,
    pub critical_ok: bool,
}

impl ServiceControl for FakeServices {
    fn restart(&mut self, name: &str) -> Result<()> {
        self.restarts.push(name.into());
        Ok(())
    }
    fn stop(&mut self, name: &str) -> Result<()> {
        self.stops.push(name.into());
        Ok(())
    }
    fn wait_healthy(&mut self, name: &str, _window_s: u64) -> Result<bool> {
        Ok(!self.crashing.iter().any(|c| c == name))
    }
    fn critical_healthy(&mut self, _min: u64) -> Result<bool> {
        Ok(self.critical_ok)
    }
    fn reboot(&mut self) -> Result<()> {
        self.reboots += 1;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// U-Boot simple command parser, enough of it to run our boot script the way
// the stock U-Boot 2015.01 (no hush) would, with its limits (tools/fwpack `uboot`):
// a command string of 512 bytes or more is refused, each `;`-token is expanded
// into a 512-byte buffer (cut at 511), a failed command does not stop the list.
// Commands: `run`, `setenv`, `saveenv`, `nand read.e`, `bootm`, `echo`,
// `bootlogo` (draws only), `env export -t -s` and `env import -t` (RAM).

use fwpack::uboot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booted {
    pub kernel: String,
    pub initrd_source: String,
    pub initrd_len: String,
    pub bootargs: String,
}

pub struct UBoot<'a> {
    pub env: &'a mut UbootEnvFile,
    /// Which loaded initrd sources boot (`bootm` succeeds); others fail `bootm`.
    pub bootable: &'a dyn Fn(&str) -> bool,
    vars: EnvVars,
    loaded_kernel: String,
    loaded_initrd: (String, String),
    ram: std::collections::BTreeMap<u64, u8>,
    pub saves: u32,
    pub log: Vec<String>,
    /// Commands U-Boot refused or cut for length: must stay empty.
    pub limit_hits: Vec<String>,
}

impl<'a> UBoot<'a> {
    pub fn power_on(
        env: &'a mut UbootEnvFile,
        bootable: &'a dyn Fn(&str) -> bool,
    ) -> Option<Booted> {
        let (b, hits) = Self::power_on_report(env, bootable);
        assert!(hits.is_empty(), "U-Boot length limits hit: {hits:?}");
        b
    }

    /// As [`power_on`], also returning the length-limit hits instead of failing on them.
    pub fn power_on_report(
        env: &'a mut UbootEnvFile,
        bootable: &'a dyn Fn(&str) -> bool,
    ) -> (Option<Booted>, Vec<String>) {
        let vars = UbootEnvFile::decode(&std::fs::read(&env.path).unwrap()).unwrap();
        let mut u = UBoot {
            env,
            bootable,
            vars,
            loaded_kernel: String::new(),
            loaded_initrd: Default::default(),
            ram: Default::default(),
            saves: 0,
            log: vec![],
            limit_hits: vec![],
        };
        let cmd = u.vars.get("bootcmd").cloned().unwrap_or_default();
        let b = u.run_command(&cmd, 0).unwrap_or(None);
        (b, u.limit_hits)
    }

    fn hex(s: &str) -> u64 {
        u64::from_str_radix(s.trim_start_matches("0x"), 16).expect("hex argument")
    }

    /// Returns Ok(Some) when a bootm succeeded (control never comes back), Err when U-Boot
    /// refused the string ("Command too long"; `run` then fails).
    fn run_command(&mut self, line: &str, depth: u32) -> std::result::Result<Option<Booted>, ()> {
        assert!(depth < 16, "run recursion");
        if line.len() >= uboot::CBSIZE {
            self.limit_hits.push(format!(
                "## Command too long! ({} bytes): {line}",
                line.len()
            ));
            return Err(());
        }
        for raw in uboot::tokens(line) {
            let (cmd, cut) = uboot::process_macros(&raw, &|k| self.vars.get(k).cloned());
            if cut {
                self.limit_hits
                    .push(format!("token cut at 511 bytes: {raw}"));
            }
            let argv: Vec<&str> = uboot::parse_line(&cmd);
            if argv.is_empty() {
                continue;
            }
            self.log.push(cmd.clone());
            match argv[0] {
                "run" => {
                    for var in &argv[1..] {
                        match self.vars.get(*var).cloned() {
                            Some(body) => match self.run_command(&body, depth + 1) {
                                Ok(Some(b)) => return Ok(Some(b)),
                                Ok(None) => {}
                                Err(()) => break,
                            },
                            None => {
                                self.log.push(format!("## Error: \"{var}\" not defined"));
                                break;
                            }
                        }
                    }
                }
                "setenv" => {
                    if argv.len() == 2 {
                        self.vars.remove(argv[1]);
                    } else {
                        self.vars.insert(argv[1].into(), argv[2..].join(" "));
                    }
                }
                "saveenv" => {
                    self.env.write_vars(&self.vars).unwrap();
                    self.saves += 1;
                }
                "echo" | "bootlogo" => {}
                "env" => match argv.as_slice() {
                    ["env", "export", "-t", "-s", size, addr, names @ ..] => {
                        let buf = uboot::export_text(&self.vars, names, Self::hex(size) as usize)
                            .expect("env export");
                        let a = Self::hex(addr);
                        for (i, b) in buf.iter().enumerate() {
                            self.ram.insert(a + i as u64, *b);
                        }
                        self.vars
                            .insert("filesize".into(), format!("{:X}", buf.len()));
                    }
                    ["env", "import", "-t", addr, size] => {
                        let a = Self::hex(addr);
                        let data: Vec<u8> = (0..Self::hex(size))
                            .map(|i| *self.ram.get(&(a + i)).unwrap_or(&0))
                            .collect();
                        uboot::import_text(&mut self.vars, &data).expect("env import");
                    }
                    _ => panic!("env command not supported by the simulator: {cmd}"),
                },
                "nand" => {
                    assert_eq!(argv[1], "read.e", "only reads in a boot script: {cmd}");
                    let (addr, src, len) = (argv[2], argv[3], argv[4]);
                    if addr == "0x22000000" {
                        self.loaded_kernel = src.into();
                    } else {
                        self.loaded_initrd = (src.into(), len.into());
                    }
                }
                "bootm" => {
                    let bootargs = self.vars.get("bootargs").cloned().unwrap_or_default();
                    // The vendor bootm strcpy's bootargs into a 516-byte stack buffer.
                    assert!(
                        bootargs.len() <= uboot::VENDOR_BOOTARGS_MAX,
                        "bootargs of {} bytes overrun the vendor bootm buffer",
                        bootargs.len()
                    );
                    if (self.bootable)(&self.loaded_initrd.0) {
                        return Ok(Some(Booted {
                            kernel: self.loaded_kernel.clone(),
                            initrd_source: self.loaded_initrd.0.clone(),
                            initrd_len: self.loaded_initrd.1.clone(),
                            bootargs,
                        }));
                    }
                    self.log.push("bootm failed".into());
                }
                other => panic!("command not supported by the simulator: {other}"),
            }
        }
        Ok(None)
    }
}
