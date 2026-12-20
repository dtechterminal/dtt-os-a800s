//! Run-time loading of the camera's own SigmaStar libraries.
//!
//! Nothing vendor-made is linked into recorderd: the `libmi_*.so`, `libcus3a.so` and
//! `libispalgo.so` that `cardv` uses are opened with `dlopen` from the camera's library
//! directory (`/customer/.vendor/lib` in DTT OS images, the stock rootfs `/lib`), the way
//! OpenIPC's divinus (MIT) does it. They are glibc 2.30 libraries, so the camera build of
//! recorderd with this feature is a dynamically linked glibc binary (README, "SigmaStar
//! integration").
//!
//! Every library is opened `RTLD_LAZY | RTLD_GLOBAL`, in dependency order, before any MI call:
//! `libmi_isp.so` and `libcus3a.so` call each other, and `libmi_vpe.so` calls
//! `MI_ISP_EnableUserspace3A` through the global scope when a channel is created.
//!
//! Loading them is a process-wide decision ([`allow_mi_libraries`]): only the subcommands that
//! drive the media hardware (`run`, `mi-probe`, `hw-test`, `ab-test`) make it. The libraries'
//! load-time constructors reach into the shared media stack, so a client subcommand (`call`,
//! `verify-log`, `recover`, the usage text) run next to a recording recorderd must never load
//! them; [`Libs::open`] refuses unless allowed. The binary itself names no vendor library
//! (its `DT_NEEDED` is the C library only; `tests/camera_binary.rs` checks the camera build).

use std::ffi::{CStr, CString, c_void};
use std::io;
use std::path::{Path, PathBuf};

/// The camera's library directory in DTT OS images (os/README.md, "Vendor image").
pub const DEFAULT_LIB_DIR: &str = "/customer/.vendor/lib";

/// Libraries in load order. The first two are support libraries the MI libraries need in the
/// global scope; the 3A pair must be global before `libmi_isp.so` resolves its imports.
pub const LIBS: &[&str] = &[
    "libcam_os_wrapper.so",
    "libmi_common.so",
    "libmi_sys.so",
    "libispalgo.so",
    "libcus3a.so",
    "libmi_isp.so",
    "libmi_sensor.so",
    "libmi_vif.so",
    "libmi_vpe.so",
    "libmi_divp.so",
    "libmi_venc.so",
    "libmi_ai.so",
    "libmi_disp.so",
    "libmi_vdisp.so",
    "libmi_ao.so",
    "libmi_rgn.so",
];

static MI_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lets this process load the MI libraries. Called once, by `main`, for the subcommands that
/// drive the media hardware; nothing else calls it.
pub fn allow_mi_libraries() {
    MI_ALLOWED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether [`allow_mi_libraries`] was called.
pub fn mi_libraries_allowed() -> bool {
    MI_ALLOWED.load(std::sync::atomic::Ordering::SeqCst)
}

/// One opened library. Never closed: the MI libraries keep threads and device descriptors
/// for the life of the process.
pub struct Lib {
    name: &'static str,
    handle: *mut c_void,
}

// SAFETY: a dlopen handle is a process-global token; dlsym is thread-safe in glibc.
unsafe impl Send for Lib {}
// SAFETY: as above; the handle is never mutated or closed.
unsafe impl Sync for Lib {}

fn dl_error() -> String {
    // SAFETY: dlerror returns NULL or a NUL-terminated string valid until the next dl call
    // on this thread; it is copied at once.
    let p = unsafe { libc::dlerror() };
    if p.is_null() {
        "unknown dlopen error".into()
    } else {
        // SAFETY: non-null, NUL-terminated (dlerror contract).
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

impl Lib {
    /// Opens `dir/name` with `RTLD_LAZY | RTLD_GLOBAL`.
    pub fn open(dir: &Path, name: &'static str) -> io::Result<Self> {
        let path = dir.join(name);
        let c = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in library path"))?;
        // SAFETY: `c` is a valid C string; dlopen runs the library's constructors, which is
        // what loading the camera's MI libraries means.
        let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL) };
        if handle.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("dlopen {}: {}", path.display(), dl_error()),
            ));
        }
        Ok(Self { name, handle })
    }

    /// Library file name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Address of `sym`, if the library exports it.
    pub fn sym(&self, sym: &str) -> Option<*mut c_void> {
        let c = CString::new(sym).ok()?;
        // SAFETY: valid handle from dlopen, valid C string.
        let p = unsafe { libc::dlsym(self.handle, c.as_ptr()) };
        (!p.is_null()).then_some(p)
    }
}

/// All libraries of [`LIBS`], opened.
pub struct Libs {
    /// Directory they came from.
    pub dir: PathBuf,
    libs: Vec<Lib>,
}

impl Libs {
    /// Opens every library of [`LIBS`] from `dir`, in order. `libm.so.6` goes into the global scope first: `libispalgo.so` calls
    /// `log2` without listing libm, and recorderd itself does not link it (run22: "undefined
    /// symbol: log2" with the vendor directory on `LD_LIBRARY_PATH`). Run recorderd with
    /// `LD_LIBRARY_PATH=/customer/.vendor/lib`, as cardv is: libmi_ai.so opens its voice
    /// library (`libAPC_LINUX.so`, no SONAME) by bare name, which only the search path finds.
    pub fn open(dir: &Path) -> io::Result<Self> {
        if !mi_libraries_allowed() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "this subcommand does not load the MI libraries (only run, mi-probe, rear-probe, hw-test and ab-test do)",
            ));
        }
        // SAFETY: a C string literal; libm's constructors are the C library's own.
        let m = unsafe { libc::dlopen(c"libm.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if m.is_null() {
            eprintln!("recorderd: dlopen libm.so.6: {}", dl_error());
        }
        let libs = LIBS
            .iter()
            .map(|n| Lib::open(dir, n))
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Self {
            dir: dir.to_owned(),
            libs,
        })
    }

    /// Looks `sym` up in every library (first match), like the global scope does. Under the
    /// lab MI tracer (`LD_PRELOAD` naming `mitrace`, tools/mitrace) the global scope is asked
    /// first, so the tracer's hooks see recorderd's calls as they see cardv's.
    pub fn sym(&self, sym: &str) -> Option<*mut c_void> {
        if traced()
            && let Ok(c) = CString::new(sym)
        {
            // SAFETY: valid C string; RTLD_DEFAULT searches the global scope.
            let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr()) };
            if !p.is_null() {
                return Some(p);
            }
        }
        self.libs.iter().find_map(|l| l.sym(sym))
    }

    /// Like [`Libs::sym`], as an error naming the symbol when missing.
    pub fn need(&self, sym: &str) -> io::Result<*mut c_void> {
        self.sym(sym).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{sym} not exported by the libraries in {}",
                    self.dir.display()
                ),
            )
        })
    }
}

/// The lab MI tracer is preloaded.
fn traced() -> bool {
    std::env::var("LD_PRELOAD").is_ok_and(|v| v.contains("mitrace"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without [`allow_mi_libraries`] nothing is opened, whatever the directory holds (the
    /// test process never allows it).
    #[test]
    fn libraries_are_refused_unless_allowed() {
        assert!(!mi_libraries_allowed());
        let e = Libs::open(Path::new(DEFAULT_LIB_DIR))
            .err()
            .expect("refused");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        let e = super::super::api::api(Path::new(DEFAULT_LIB_DIR))
            .err()
            .expect("refused");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }
}
