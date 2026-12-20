//! The camera build of recorderd links no vendor library: its `DT_NEEDED` entries are the C
//! library's only, so running any subcommand loads no MI library and runs none of their
//! load-time constructors. The MI libraries come in only through `dlopen`, which the
//! subcommands that drive the media hardware alone may do (`hal::sigmastar::dl`,
//! `allow_mi_libraries`; README "Client subcommands").
//!
//! Checks the binary named by `RECORDERD_CAMERA_BIN`, else the cross build at
//! `target/armv7-unknown-linux-gnueabihf/release/recorderd` (`./build.sh` runs this test after
//! every camera build). Without either it says so and passes: a host-only checkout has no
//! camera binary.

use std::path::PathBuf;

/// What a camera binary may need: glibc's own libraries.
const ALLOWED: &[&str] = &[
    "libc.so.6",
    "libm.so.6",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "libgcc_s.so.1",
    "ld-linux-armhf.so.3",
];

/// `DT_NEEDED`, `DT_RPATH` and `DT_RUNPATH` strings of a 32-bit little-endian ELF.
fn dynamic_strings(d: &[u8]) -> Result<Vec<(i32, String)>, String> {
    let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) as usize;
    if d.len() < 52 || &d[..4] != b"\x7fELF" || d[4] != 1 || d[5] != 1 {
        return Err("not a 32-bit little-endian ELF".into());
    }
    let (phoff, phentsize, phnum) = (u32_at(0x1c), u16_at(0x2a), u16_at(0x2c));
    let phs: Vec<[usize; 5]> = (0..phnum)
        .map(|i| {
            let o = phoff + i * phentsize;
            // p_type, p_offset, p_vaddr, p_filesz
            [u32_at(o), u32_at(o + 4), u32_at(o + 8), u32_at(o + 16), 0]
        })
        .collect();
    let to_off = |va: usize| {
        phs.iter()
            .find(|p| p[0] == 1 && p[2] <= va && va < p[2] + p[3])
            .map(|p| p[1] + va - p[2])
    };
    let dynamic = phs
        .iter()
        .find(|p| p[0] == 2)
        .ok_or("no PT_DYNAMIC: a static binary")?;
    let entries: Vec<(i32, usize)> = (0..dynamic[3] / 8)
        .map(|i| {
            let o = dynamic[1] + i * 8;
            (u32_at(o) as i32, u32_at(o + 4))
        })
        .take_while(|(tag, _)| *tag != 0)
        .collect();
    let strtab = entries
        .iter()
        .find(|(t, _)| *t == 5)
        .and_then(|(_, v)| to_off(*v))
        .ok_or("no DT_STRTAB")?;
    Ok(entries
        .iter()
        .filter(|(t, _)| matches!(t, 1 | 15 | 29))
        .map(|(t, v)| {
            let s = &d[strtab + v..];
            let end = s.iter().position(|b| *b == 0).unwrap_or(s.len());
            (*t, String::from_utf8_lossy(&s[..end]).into_owned())
        })
        .collect())
}

#[test]
fn the_camera_binary_needs_no_vendor_library() {
    let path = std::env::var_os("RECORDERD_CAMERA_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../target/armv7-unknown-linux-gnueabihf/release/recorderd")
        });
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!(
            "no camera binary at {} (build it with recorderd/build.sh); not checked",
            path.display()
        );
        return;
    };
    let strings = dynamic_strings(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let needed: Vec<&str> = strings
        .iter()
        .filter(|(t, _)| *t == 1)
        .map(|(_, s)| s.as_str())
        .collect();
    assert!(!needed.is_empty(), "{}: no DT_NEEDED", path.display());
    for n in &needed {
        assert!(
            ALLOWED.contains(n),
            "{}: DT_NEEDED {n}: only the C library may be linked; the MI libraries are dlopened by run, mi-probe, hw-test and ab-test alone",
            path.display()
        );
    }
    eprintln!("{}: DT_NEEDED {needed:?}", path.display());
}

/// The parser itself, on a hand-made ELF: DT_NEEDED found, a vendor name caught.
#[test]
fn the_elf_reader_finds_needed_entries() {
    // ELF header (52 bytes), one PT_LOAD and one PT_DYNAMIC, then the dynamic table and the
    // string table, all in one segment mapped at 0.
    let mut d = vec![0u8; 0x200];
    d[..6].copy_from_slice(b"\x7fELF\x01\x01");
    let put = |d: &mut Vec<u8>, o: usize, v: u32| d[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut d, 0x1c, 52); // e_phoff
    d[0x2a] = 32; // e_phentsize
    d[0x2c] = 2; // e_phnum
    // PT_LOAD: offset 0, vaddr 0, filesz 0x200.
    put(&mut d, 52, 1);
    put(&mut d, 52 + 16, 0x200);
    // PT_DYNAMIC at 0x100, 4 entries.
    put(&mut d, 84, 2);
    put(&mut d, 84 + 4, 0x100);
    put(&mut d, 84 + 8, 0x100);
    put(&mut d, 84 + 16, 32);
    let strtab = 0x180;
    let names = b"\0libc.so.6\0libmi_sys.so\0";
    d[strtab..strtab + names.len()].copy_from_slice(names);
    for (i, (tag, val)) in [(5u32, strtab as u32), (1, 1), (1, 11), (0, 0)]
        .iter()
        .enumerate()
    {
        put(&mut d, 0x100 + i * 8, *tag);
        put(&mut d, 0x100 + i * 8 + 4, *val);
    }
    let s = dynamic_strings(&d).unwrap();
    assert_eq!(
        s,
        [(1, "libc.so.6".to_owned()), (1, "libmi_sys.so".to_owned())]
    );
    assert!(!ALLOWED.contains(&s[1].1.as_str()));
}
