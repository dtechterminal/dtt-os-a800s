//! Test only: PID 1 of the QEMU test (run.sh). Writes, erases and reads a simulated NAND chip
//! from four threads, raw and through UBIFS, while dtt_flash_cpu loads and is switched on and
//! off. Prints PASS or what went wrong.
use std::ffi::{CString, c_char, c_int, c_long, c_ulong, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::{thread, time::Duration};

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn ioctl(fd: c_int, op: c_int, ...) -> c_int;
    fn mount(
        s: *const c_char,
        t: *const c_char,
        f: *const c_char,
        fl: c_ulong,
        d: *const c_void,
    ) -> c_int;
    fn umount(t: *const c_char) -> c_int;
    fn reboot(how: c_int) -> c_int;
}
const INIT_MODULE: c_long = 128;
const DELETE_MODULE: c_long = 129;
const O_NONBLOCK: c_int = 0o4000;
const POWER_OFF: c_int = 0x4321_fedc;
const MEMERASE: c_int = 0x4008_4d02;
const UBI_IOCMKVOL: c_int = 0x4098_6f00;
const BLOCK: usize = 128 * 1024;
const PAGE: usize = 2048;
const ROUNDS: u32 = 24;

fn os_err() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn fs_mount(what: &str, at: &str, kind: &str) {
    let (w, a, k) = (
        CString::new(what).unwrap(),
        CString::new(at).unwrap(),
        CString::new(kind).unwrap(),
    );
    let r = unsafe { mount(w.as_ptr(), a.as_ptr(), k.as_ptr(), 0, std::ptr::null()) };
    assert!(r == 0, "mount {what}: {}", os_err());
}

fn count(name: &str) -> u32 {
    let text = fs::read_to_string(format!("/sys/module/dtt_flash_cpu/parameters/{name}")).unwrap();
    text.trim().parse().unwrap()
}

fn enable(on: bool) {
    let to = if on { "1" } else { "0" };
    fs::write("/sys/module/dtt_flash_cpu/parameters/enabled", to).unwrap();
}

/// What belongs in a block: different for every partition, block and round.
fn pattern(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9) | 1;
    let mut v = Vec::with_capacity(len);
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

fn open_part(n: u32) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/dev/mtd{n}"))
        .unwrap()
}

fn erase(f: &File, block: u32) {
    let e: [u32; 2] = [block * BLOCK as u32, BLOCK as u32];
    let r = unsafe { ioctl(f.as_raw_fd(), MEMERASE, e.as_ptr()) };
    assert!(r == 0, "erase block {block}: {}", os_err());
}

fn read_block(f: &mut File, block: u32) -> Vec<u8> {
    let mut v = vec![0; BLOCK];
    f.seek(SeekFrom::Start(u64::from(block) * BLOCK as u64)).unwrap();
    f.read_exact(&mut v).unwrap();
    v
}

/// Thread `t` owns blocks t, t + 4, … of partitions 0 and 1. In each round it erases one, sees
/// it empty, writes it in pieces of one to many pages, reads it back, and reads another of its
/// blocks: a wrong address would show there or in another thread's.
fn raw(t: u32) {
    let mut parts = [open_part(0), open_part(1)];
    let id = |p: usize, b: u32, r: u32| (p as u32 + 1) * 1_000_000 + b * 1000 + r;
    let mut last = [[None::<u32>; 4]; 2];
    for r in 0..ROUNDS {
        let (p, k) = ((r % 2) as usize, r / 2 % 4);
        let b = t + 4 * k;
        erase(&parts[p], b);
        assert!(read_block(&mut parts[p], b).iter().all(|x| *x == 0xff), "block not empty");
        let data = pattern(id(p, b, r), BLOCK);
        let piece = PAGE << (r % 7);
        for (i, d) in data.chunks(piece).enumerate() {
            let at = u64::from(b) * BLOCK as u64 + (i * piece) as u64;
            parts[p].seek(SeekFrom::Start(at)).unwrap();
            parts[p].write_all(d).unwrap();
        }
        last[p][k as usize] = Some(r);
        for (p, rounds) in last.iter().enumerate() {
            for (k, r) in rounds.iter().enumerate() {
                if let Some(r) = r {
                    let b = t + 4 * k as u32;
                    assert!(
                        read_block(&mut parts[p], b) == pattern(id(p, b, *r), BLOCK),
                        "mtd{p} block {b} differs"
                    );
                }
            }
        }
    }
}

fn file_data(t: u32, i: u32) -> Vec<u8> {
    pattern(t * 7919 + i + 1, 3000 + (t * 31 + i * 977) as usize % 150_000)
}

/// Settings and logs as the camera writes them: a new file, fsync, rename over the old one.
fn files(t: u32) {
    for i in 0..60 {
        let (tmp, name) = (format!("/mnt/{t}.tmp"), format!("/mnt/{t}-{}", i % 5));
        let mut f = File::create(&tmp).unwrap();
        f.write_all(&file_data(t, i)).unwrap();
        if i % 3 != 0 {
            f.sync_all().unwrap();
        }
        drop(f);
        fs::rename(&tmp, &name).unwrap();
    }
}

fn check_files() {
    for t in 0..4 {
        for i in 55..60 {
            let got = fs::read(format!("/mnt/{t}-{}", i % 5)).unwrap();
            assert!(got == file_data(t, i), "file {t}-{} differs", i % 5);
        }
    }
}

/// Runs `f` in four threads. While they run, the module is switched off and on.
fn four(toggle: bool, f: fn(u32)) {
    static BAD: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicBool = AtomicBool::new(false);
    DONE.store(false, Relaxed);
    let switch = toggle.then(|| {
        thread::spawn(|| {
            let mut on = false;
            while !DONE.load(Relaxed) {
                enable(on);
                on = !on;
                thread::sleep(Duration::from_millis(3));
            }
            enable(true);
        })
    });
    let all: Vec<_> = (0..4).map(|t| thread::spawn(move || f(t))).collect();
    for h in all {
        if h.join().is_err() {
            BAD.fetch_add(1, Relaxed);
        }
    }
    DONE.store(true, Relaxed);
    if let Some(s) = switch {
        s.join().unwrap();
    }
    assert_eq!(BAD.load(Relaxed), 0);
}

fn make_volume() {
    // struct ubi_mkvol_req: vol_id, alignment, bytes, vol_type, 1 + 2 + 4 pad, name[128].
    let mut q = [0u8; 152];
    q[4..8].copy_from_slice(&1i32.to_le_bytes());
    q[8..16].copy_from_slice(&(60i64 * 126_976).to_le_bytes());
    q[16] = 3; // dynamic
    q[18..20].copy_from_slice(&3i16.to_le_bytes());
    q[24..27].copy_from_slice(b"dtt");
    let ubi = File::open("/dev/ubi0").unwrap();
    let r = unsafe { ioctl(ubi.as_raw_fd(), UBI_IOCMKVOL, q.as_ptr()) };
    assert!(r >= 0, "mkvol: {}", os_err());
}

fn test() {
    four(false, raw);
    println!("raw without the module: ok");

    let ko = fs::read("/dtt_flash_cpu.ko").unwrap();
    // Loaded while the chip is busy.
    let busy: Vec<_> = (0..4).map(|t| thread::spawn(move || raw(t))).collect();
    thread::sleep(Duration::from_millis(50));
    let r = unsafe { syscall(INIT_MODULE, ko.as_ptr(), ko.len(), c"".as_ptr()) };
    assert!(r == 0, "insmod: {}", os_err());
    for h in busy {
        h.join().unwrap();
    }
    println!("raw while it loads: ok, {} writes, {} erases by it", count("writes"), count("erases"));

    let (w, e) = (count("writes"), count("erases"));
    four(false, raw);
    assert_eq!(count("erases") - e, 4 * ROUNDS, "every erase goes through the module");
    assert!(count("writes") - w >= 4 * ROUNDS);
    four(true, raw);
    println!("raw with it, and switched on and off: ok");

    make_volume();
    fs::create_dir_all("/mnt").unwrap();
    fs_mount("ubi0:dtt", "/mnt", "ubifs");
    let w = count("writes");
    four(false, files);
    assert!(count("writes") > w, "UBIFS writes go through the module");
    check_files();
    four(true, files);
    check_files();
    assert!(unsafe { umount(c"/mnt".as_ptr()) } == 0, "umount: {}", os_err());
    fs_mount("ubi0:dtt", "/mnt", "ubifs");
    check_files();
    println!("UBIFS, and read again after a new mount: ok");

    let r = unsafe { syscall(DELETE_MODULE, c"dtt_flash_cpu".as_ptr(), O_NONBLOCK) };
    assert!(r != 0, "it could be unloaded");
    println!("{} writes and {} erases by the module", count("writes"), count("erases"));
}

fn main() {
    fs_mount("proc", "/proc", "proc");
    fs_mount("sysfs", "/sys", "sysfs");
    fs_mount("devtmpfs", "/dev", "devtmpfs");
    let ok = std::panic::catch_unwind(test).is_ok();
    println!("{}", if ok { "PASS" } else { "FAIL" });
    unsafe { reboot(POWER_OFF) };
}
