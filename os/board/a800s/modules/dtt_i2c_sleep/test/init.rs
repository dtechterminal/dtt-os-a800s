//! Test only: PID 1 of the QEMU test (run.sh). Loads and unloads dtt_i2c_sleep over and over
//! while fake_i2c2 keeps the bus busy, then lets transfers fail. Prints PASS or what went wrong.
use std::ffi::{CString, c_char, c_int, c_long, c_ulong, c_void};
use std::{fs, thread::sleep, time::Duration};

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn mount(
        s: *const c_char,
        t: *const c_char,
        f: *const c_char,
        fl: c_ulong,
        d: *const c_void,
    ) -> c_int;
    fn reboot(how: c_int) -> c_int;
}
const INIT_MODULE: c_long = 128;
const DELETE_MODULE: c_long = 129;
const O_NONBLOCK: c_int = 0o4000;
const POWER_OFF: c_int = 0x4321_fedc;

fn insmod(path: &str) {
    let ko = fs::read(path).unwrap();
    let r = unsafe { syscall(INIT_MODULE, ko.as_ptr(), ko.len(), c"".as_ptr()) };
    assert!(r == 0, "insmod {path}: {}", std::io::Error::last_os_error());
}

fn rmmod() {
    let r = unsafe { syscall(DELETE_MODULE, c"dtt_i2c_sleep".as_ptr(), O_NONBLOCK) };
    assert!(r == 0, "rmmod: {}", std::io::Error::last_os_error());
}

fn count(module: &str, name: &str) -> u32 {
    let text = fs::read_to_string(format!("/sys/module/{module}/parameters/{name}")).unwrap();
    text.trim().parse().unwrap()
}

fn fail_mode(n: u32) {
    fs::write("/sys/module/fake_i2c2/parameters/fail", n.to_string()).unwrap();
}

/// Waits for `f`, up to 30 s.
fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..3000 {
        if f() {
            return;
        }
        sleep(Duration::from_millis(10));
    }
    panic!("waited 30 s for: {what}");
}

fn test() {
    insmod("/fake_i2c2.ko");
    let mine = |n: &str| count("dtt_i2c_sleep", n);
    until("traffic without the module", || {
        count("fake_i2c2", "checked") > 100
    });
    assert_eq!(count("fake_i2c2", "served"), 0);

    let mut transfers = 0;
    for i in 0..ROUNDS {
        insmod("/dtt_i2c_sleep.ko");
        // Between nothing and 15 ms, so that the unload meets every part of a transfer.
        sleep(Duration::from_micros(u64::from(i * 7919 % 15_000)));
        if i % 10 == 0 {
            until("transfers of the module", || {
                mine("transfers") > 20 && mine("passed") > 20
            });
        }
        transfers += mine("transfers");
        assert_eq!(mine("fallbacks"), 0);
        rmmod();
    }
    println!("{ROUNDS} loads and unloads, about {transfers} transfers by the module");

    insmod("/dtt_i2c_sleep.ko");
    fail_mode(3);
    until("late transfers", || mine("polls") > 10);
    // A host that stalls for 20 ms can turn one into a timeout; the bus must stay the module's.
    assert!(mine("fallbacks") < 5);
    rmmod();

    for mode in [1, 2, 4] {
        fail_mode(0);
        insmod("/dtt_i2c_sleep.ko");
        until("transfers of the module", || mine("transfers") > 5);
        fail_mode(mode);
        until("five fallbacks", || mine("fallbacks") == 5);
        let (served, checked) = (count("fake_i2c2", "served"), count("fake_i2c2", "checked"));
        until("more traffic", || {
            count("fake_i2c2", "checked") > checked + 100
        });
        assert_eq!(mine("fallbacks"), 5);
        assert_eq!(
            count("fake_i2c2", "served"),
            served,
            "the module still has the bus"
        );
        rmmod();
        println!("mode {mode}: five fallbacks, then the stock function has the bus");
    }
    let checked = count("fake_i2c2", "checked");
    until("more traffic", || {
        count("fake_i2c2", "checked") > checked + 100
    });
    println!(
        "{} transfers compared, {} errors",
        count("fake_i2c2", "checked"),
        count("fake_i2c2", "errors")
    );
    assert_eq!(count("fake_i2c2", "errors"), 0);
}

const ROUNDS: u32 = 300;

fn main() {
    for (kind, at) in [("proc", "/proc"), ("sysfs", "/sys")] {
        let (kind, at) = (CString::new(kind).unwrap(), CString::new(at).unwrap());
        unsafe {
            mount(
                kind.as_ptr(),
                at.as_ptr(),
                kind.as_ptr(),
                0,
                std::ptr::null(),
            )
        };
    }
    println!(
        "{}",
        if std::panic::catch_unwind(test).is_ok() {
            "PASS"
        } else {
            "FAIL"
        }
    );
    unsafe { reboot(POWER_OFF) };
}
