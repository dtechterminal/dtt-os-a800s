//! The RAM-to-flash save of the stock settings store (docs/CAMERA-ISSUES.md A43).

use std::path::PathBuf;

use dtt_supervisor::nvpersist::{Persist, complete_store, write_atomic};

/// A store as nvconf writes it: magic, a field, the body length, `HDR\n`, `key=value;;` lines.
fn store(lines: &[&str]) -> Vec<u8> {
    let body: String = lines.iter().map(|l| format!("{l};;\n")).collect();
    let mut b = vec![0x78, 0x56, 0x34, 0x12, 0x5b, 0, 0, 0];
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend_from_slice(b"HDR\n");
    b.extend_from_slice(body.as_bytes());
    b
}

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("dtt-nvpersist-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("tmp")).unwrap();
        std::fs::create_dir_all(d.join("config")).unwrap();
        Dir(d)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_complete_store_is_recognised() {
    let s = store(&["Camera.Menu.BootMusic=ON", "Camera.Menu.SpeedStamp=OFF"]);
    assert!(complete_store(&s));
    assert!(
        !complete_store(&s[..s.len() - 5]),
        "cut short while nvconf writes"
    );
    let mut wrong = s.clone();
    wrong[0] = 0;
    assert!(!complete_store(&wrong), "no magic");
    assert!(!complete_store(b""));
}

#[test]
fn a_settled_change_is_saved_and_only_once() {
    let d = Dir::new("save");
    let (live, flash) = (
        d.0.join("tmp/cgi_config.bin"),
        d.0.join("config/cgi_config.bin"),
    );
    std::fs::write(&flash, store(&["Camera.Menu.BootMusic=ON"])).unwrap();
    std::fs::write(&live, store(&["Camera.Menu.BootMusic=ON"])).unwrap();
    let mut p = Persist::parse(&format!("{}:{}", live.display(), flash.display())).unwrap();
    assert!(!p.check().unwrap(), "first look");
    assert!(!p.check().unwrap(), "same as flash");

    // The app turns the startup sound off: nvconf rewrites the RAM copy.
    let off = store(&["Camera.Menu.BootMusic=OFF"]);
    std::fs::write(&live, &off).unwrap();
    assert!(!p.check().unwrap(), "just changed: wait a check");
    assert!(p.check().unwrap(), "settled: saved");
    assert_eq!(std::fs::read(&flash).unwrap(), off);
    assert!(!p.check().unwrap(), "saved once");
    let left: Vec<_> = std::fs::read_dir(d.0.join("config"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 1, "no temporary file left: {left:?}");
}

#[test]
fn a_half_written_store_is_not_saved() {
    let d = Dir::new("half");
    let (live, flash) = (
        d.0.join("tmp/cgi_config.bin"),
        d.0.join("config/cgi_config.bin"),
    );
    let good = store(&["Camera.Menu.BootMusic=ON"]);
    std::fs::write(&flash, &good).unwrap();
    let off = store(&["Camera.Menu.BootMusic=OFF"]);
    std::fs::write(&live, &off[..off.len() - 4]).unwrap();
    let mut p = Persist::new(&live, &flash);
    p.check().unwrap();
    assert!(!p.check().unwrap());
    assert_eq!(
        std::fs::read(&flash).unwrap(),
        good,
        "flash keeps the last good copy"
    );
}

#[test]
fn no_ram_copy_no_save() {
    let d = Dir::new("none");
    let mut p = Persist::new(
        d.0.join("tmp/cgi_config.bin"),
        d.0.join("config/cgi_config.bin"),
    );
    assert!(!p.check().unwrap());
    assert!(!p.check().unwrap());
    assert!(Persist::parse("nocolon").is_none());
}

#[test]
fn atomic_write_replaces_and_keeps_the_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let d = Dir::new("atomic");
    let f = d.0.join("config/cgi_config.bin");
    std::fs::write(&f, b"old").unwrap();
    write_atomic(&f, b"new", 0o755).unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), b"new");
    assert_eq!(
        std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
        0o755
    );
}
