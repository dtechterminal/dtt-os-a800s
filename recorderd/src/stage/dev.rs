//! `/dev/dtt_vstage`, the kernel module's device: the numbers and layouts of its
//! `dtt_vstage.h`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use super::{ALIGN, BLOCK, Dev, Sizes};

/// The device's path.
pub const PATH: &str = "/dev/dtt_vstage";
const MEDIA: u32 = u32::MAX;

#[repr(C)]
#[derive(Default)]
struct Info {
    blocks: u32,
    copies: u32,
    early: u32,
    early_max_us: u32,
    copy_dead: u32,
    fat_step: u32,
    fat_dead: u32,
    vendor_sizes: u32,
}

#[repr(C)]
#[derive(Default)]
struct Copy {
    src_phys: u64,
    src_block: u32,
    src_off: u32,
    dst_block: u32,
    dst_off: u32,
    len: u32,
    waited_us: u32,
}

#[repr(C)]
#[derive(Default)]
struct Fat {
    fd: i32,
    len: u32,
    upto: u64,
    size: u64,
    mapped: u64,
    allocated: u64,
}

const fn code(dir: u32, nr: u32, size: usize) -> u32 {
    dir << 30 | (size as u32) << 16 | (b'V' as u32) << 8 | nr
}
const INFO: u32 = code(2, 1, size_of::<Info>());
const COPY: u32 = code(3, 2, size_of::<Copy>());
const FATCHECK: u32 = code(3, 3, size_of::<Fat>());
const PREALLOC: u32 = code(3, 4, size_of::<Fat>());
const RAISE: u32 = code(3, 5, size_of::<Fat>());
const _: () = assert!(size_of::<Info>() == 32 && size_of::<Copy>() == 32 && size_of::<Fat>() == 40);

/// The open device and its memory.
pub struct Module {
    file: File,
    base: *mut u8,
    blocks: usize,
}

// SAFETY: a mapping and a descriptor, both usable from any thread; the module has its locks.
unsafe impl Send for Module {}
// SAFETY: as above.
unsafe impl Sync for Module {}

impl Module {
    /// Opens the device and maps its blocks. The module takes one user at a time.
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(PATH)?;
        let mut info = Info::default();
        call(&file, INFO, &mut info)?;
        if info.copy_dead != 0 || info.fat_dead != 0 {
            return Err(io::Error::other("the module has given up; see dmesg"));
        }
        let blocks = info.blocks as usize;
        // SAFETY: a new shared mapping of the device, unmapped in drop.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                blocks * BLOCK,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            file,
            base: base.cast(),
            blocks,
        })
    }

    fn fat(&self, op: u32, file: &File, len: usize, upto: u64) -> io::Result<Sizes> {
        let mut a = Fat {
            fd: file.as_raw_fd(),
            len: len as u32,
            upto,
            ..Fat::default()
        };
        call(&self.file, op, &mut a)?;
        Ok(Sizes {
            size: a.size,
            mapped: a.mapped,
            allocated: a.allocated,
        })
    }
}

fn call<T>(file: &File, op: u32, arg: &mut T) -> io::Result<()> {
    // SAFETY: every op above names the size of the struct it is called with, and the module
    // keeps no pointer.
    match unsafe { libc::ioctl(file.as_raw_fd(), op as _, std::ptr::from_mut(arg)) } {
        r if r < 0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `open`; whoever has a frame holds the stage, and so this.
        unsafe { libc::munmap(self.base.cast(), self.blocks * BLOCK) };
    }
}

impl Dev for Module {
    fn memory(&self) -> (*mut u8, usize) {
        (self.base, self.blocks)
    }

    fn copy_media(&self, phys: u64, block: usize, off: usize, len: usize) -> io::Result<()> {
        let mut c = Copy {
            src_phys: phys,
            src_block: MEDIA,
            dst_block: block as u32,
            dst_off: off as u32,
            len: len as u32,
            ..Copy::default()
        };
        call(&self.file, COPY, &mut c)
    }

    fn copy(&self, from: (usize, usize), to: (usize, usize), len: usize) -> io::Result<()> {
        let mut c = Copy {
            src_block: from.0 as u32,
            src_off: from.1 as u32,
            dst_block: to.0 as u32,
            dst_off: to.1 as u32,
            len: len as u32,
            ..Copy::default()
        };
        call(&self.file, COPY, &mut c)
    }

    /// The module proves on a file of ours where the driver keeps the limit of direct writes.
    fn check_dir(&self, dir: &Path) -> io::Result<()> {
        let path = dir.join(".dtt-stage.tmp");
        let _ = std::fs::remove_file(&path);
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        let r = (|| {
            self.fat(FATCHECK, &f, 0, 0)?;
            f.write_all(&[0; ALIGN])?;
            self.fat(FATCHECK, &f, 0, 0).map(|_| ())
        })();
        drop(f);
        let _ = std::fs::remove_file(&path);
        r
    }

    fn open_direct(&self, path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(path)
    }

    fn prealloc(&self, file: &File, len: usize) -> io::Result<Sizes> {
        self.fat(PREALLOC, file, len, 0)
    }

    fn raise(&self, file: &File, upto: u64) -> io::Result<Sizes> {
        self.fat(RAISE, file, 0, upto)
    }
}
