//! The browser builds `FW_DR2800.bin` with the library (`sdcard::build_install`,
//! compiled to wasm); owners and agents build it with the command line
//! (`vendor`, `misc`, `pack --misc --boot-env stock --mma-heap 0x10000000`). These tests prove the two give the same
//! bytes, and that the pure-Rust squashfs is equivalent to squashfs-tools'
//! (`mksquashfs`/`unsquashfs`, which the command line used before): same
//! entries, types, permissions, owners, contents and link targets.
//! Synthetic stock image only (`fwpack::synth`); no vendor file (D9).

use fwpack::tree::{Kind, Tree};
use fwpack::{image, sdcard, sqfs, synth, vendor};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const PACKTIME: &str = "20261219120000";

fn cli(args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_dtt-fwpack"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "dtt-fwpack {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_and_library_make_the_same_image() {
    let d = tempfile::tempdir().unwrap();
    let p = |n: &str| d.path().join(n).to_str().unwrap().to_string();
    std::fs::write(p("stock.bin"), synth::stock()).unwrap();
    std::fs::write(p("slot.img"), synth::slot()).unwrap();
    let pics = synth::misc_pictures();
    let mut misc_args = vec!["misc".to_string(), "--stock".into(), p("stock.bin")];
    for (n, b) in &pics {
        std::fs::write(p(n), b).unwrap();
        misc_args.push("--file".into());
        misc_args.push(format!("{n}={}", p(n)));
    }
    misc_args.extend(["-o".into(), p("misc.img")]);

    cli(&["vendor", &p("stock.bin"), &p("vendor")]);
    cli(&misc_args.iter().map(String::as_str).collect::<Vec<_>>());
    cli(&[
        "pack",
        "--stock",
        &p("stock.bin"),
        "--slot",
        &p("slot.img"),
        "--vendor",
        &p("vendor/vendor.sqfs"),
        "--misc",
        &p("misc.img"),
        "--packtime",
        PACKTIME,
        "--boot-env",
        sdcard::BOOT_ENV,
        "--mma-heap",
        sdcard::MEDIA_HEAP,
        "-o",
        &p("FW_DR2800.bin"),
    ]);
    cli(&["check", &p("FW_DR2800.bin")]);
    let by_cli = std::fs::read(p("FW_DR2800.bin")).unwrap();

    let mut calls = 0;
    let lib = sdcard::build_install(
        &synth::stock(),
        &synth::slot(),
        &pics,
        PACKTIME,
        &mut |_, _| calls += 1,
    )
    .unwrap();
    assert!(calls > 0, "progress was reported");
    assert_eq!(
        image::sha256_hex(&by_cli),
        image::sha256_hex(&lib.image),
        "the command line and the library (the site's wasm) build the same FW_DR2800.bin"
    );
    assert_eq!(by_cli, lib.image);
    sdcard::check_install(&lib.image).unwrap();
}

fn tool(name: &str) -> bool {
    Command::new(name).arg("-version").output().is_ok()
}

/// (type, mode, content or target) per path; mtimes left out (mksquashfs takes them
/// from the disk), link modes left out (macOS stores 0755 for links, Linux 0777,
/// and the kernel ignores them).
fn shape(t: &Tree) -> Shape {
    let mut m: Shape = t
        .nodes
        .iter()
        .map(|(k, n)| {
            let v = match &n.kind {
                Kind::Dir => ('d', n.mode, vec![]),
                Kind::File(d) => ('-', n.mode, d.clone()),
                Kind::Symlink(s) => ('l', 0, s.as_bytes().to_vec()),
            };
            (k.clone(), v)
        })
        .collect();
    m.insert(String::new(), ('d', t.root_mode, vec![]));
    m
}

type Shape = BTreeMap<String, (char, u32, Vec<u8>)>;

/// Equal, or a panic naming each path that differs (not the whole tree).
fn same(what: &str, got: &Shape, want: &Shape) {
    let keys: std::collections::BTreeSet<&String> = got.keys().chain(want.keys()).collect();
    let diff: Vec<String> = keys
        .into_iter()
        .filter(|k| got.get(*k) != want.get(*k))
        .map(|k| {
            let d = |v: Option<&(char, u32, Vec<u8>)>| {
                v.map_or("missing".into(), |(t, m, c)| {
                    format!("{t} {m:o} {} bytes", c.len())
                })
            };
            format!("/{k}: got {}, want {}", d(got.get(k)), d(want.get(k)))
        })
        .collect();
    assert!(diff.is_empty(), "{what}:\n{}", diff.join("\n"));
}

/// A tree read back from a directory `unsquashfs` made.
fn from_dir(root: &Path) -> Tree {
    use std::os::unix::fs::PermissionsExt;
    let mut t = Tree {
        root_mode: std::fs::metadata(root).unwrap().permissions().mode() & 0o7777,
        root_mtime: 0,
        nodes: BTreeMap::new(),
    };
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().to_str().unwrap().to_string();
            let m = std::fs::symlink_metadata(&p).unwrap();
            let mode = m.permissions().mode() & 0o7777;
            let kind = if m.file_type().is_symlink() {
                Kind::Symlink(std::fs::read_link(&p).unwrap().to_str().unwrap().into())
            } else if m.is_dir() {
                todo.push(p.clone());
                Kind::Dir
            } else {
                Kind::File(std::fs::read(&p).unwrap())
            };
            t.nodes.insert(
                rel,
                fwpack::tree::Node {
                    kind,
                    mode,
                    mtime: 0,
                },
            );
        }
    }
    t
}

/// The image the site builds has the vendor strip of the command line: each stock
/// watermark bitmap is a link into `/run/dtt/watermark` (the DTT OS logo or blank,
/// chosen on the camera), and the ADAS data is gone while cardv stays.
#[test]
fn built_image_links_the_watermark_and_has_no_adas_data() {
    let lib = sdcard::build_install(
        &synth::stock(),
        &synth::slot(),
        &synth::misc_pictures(),
        PACKTIME,
        &mut |_, _| {},
    )
    .unwrap();
    let p = image::parse(&lib.image).unwrap();
    let t = sqfs::read(image::payload(&lib.image, &p, "customer.es").unwrap()).unwrap();
    let bc = ".vendor/bootconfig";
    for m in vendor::WATERMARKS {
        let n = t.get(&format!("{bc}/bin/{m}")).unwrap();
        assert_eq!(
            n.kind,
            Kind::Symlink(format!("{}/{m}", vendor::WATERMARK_DIR)),
            "{m}"
        );
    }
    for (d, _) in vendor::DROP_BOOTCONFIG {
        assert!(!t.exists(&format!("{bc}/{d}")), "{d}");
    }
    assert!(!t.nodes.keys().any(|k| k.contains("adas")), "no ADAS data");
    assert!(matches!(
        t.get(&format!("{bc}/bin/cardv")).unwrap().kind,
        Kind::File(_)
    ));
}

/// The vendor tree of the synthetic stock image and the stock customer tree.
fn trees() -> Vec<(&'static str, Tree)> {
    let stock = synth::stock();
    let p = image::open_stock(&stock).unwrap();
    let v = vendor::build(&stock, &p, None, &mut |_, _| {}).unwrap();
    vec![("customer", synth::customer_tree()), ("vendor", v.tree)]
}

#[test]
fn unsquashfs_reads_our_squashfs_as_written() {
    if !tool("unsquashfs") {
        eprintln!("SKIPPED: no unsquashfs (squashfs-tools) on this machine");
        return;
    }
    for (what, t) in trees() {
        let d = tempfile::tempdir().unwrap();
        let img = d.path().join("ours.sqfs");
        std::fs::write(&img, sqfs::write(&t, &mut |_, _| {}).unwrap()).unwrap();
        // Contents, types and link targets from what unsquashfs extracts. Not the
        // modes: as a plain user it creates files through the umask and drops
        // setuid, so those come from its listing below.
        let out = d.path().join("x");
        let st = Command::new("unsquashfs")
            .args(["-q", "-n", "-d"])
            .arg(&out)
            .arg(&img)
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "{what}: {}",
            String::from_utf8_lossy(&st.stderr)
        );
        assert!(
            st.stderr.is_empty(),
            "{what}: unsquashfs warned: {}",
            String::from_utf8_lossy(&st.stderr)
        );
        let no_modes =
            |m: Shape| -> Shape { m.into_iter().map(|(k, (t, _, c))| (k, (t, 0, c))).collect() };
        same(
            what,
            &no_modes(shape(&from_dir(&out))),
            &no_modes(shape(&t)),
        );
        // Modes (setuid included) and owners as stored, from `unsquashfs -lln`.
        let ls = Command::new("unsquashfs")
            .arg("-lln")
            .arg(&img)
            .output()
            .unwrap();
        assert!(ls.status.success(), "{what}: unsquashfs -lln failed");
        let mut listed = Shape::new();
        for l in String::from_utf8(ls.stdout).unwrap().lines() {
            let Some(kind) = l.chars().next().filter(|c| "dl-".contains(*c)) else {
                continue;
            };
            let (fields, path) = split5(l);
            assert_eq!(fields[1], "0/0", "{what}: {l}: owned by root");
            let path = path
                .split(" -> ")
                .next()
                .unwrap()
                .trim_start_matches("squashfs-root")
                .trim_start_matches('/');
            let mode = if kind == 'l' { 0 } else { perm(&l[1..10]) };
            listed.insert(path.to_string(), (kind, mode, vec![]));
        }
        let no_data = |m: Shape| -> Shape {
            m.into_iter()
                .map(|(k, (t, mo, _))| (k, (t, mo, vec![])))
                .collect()
        };
        same(what, &listed, &no_data(shape(&t)));
    }
}

/// The first five fields of an `ls -l`-style line and the rest (the path).
fn split5(l: &str) -> (Vec<&str>, &str) {
    let mut rest = l;
    let mut fields = vec![];
    for _ in 0..5 {
        let t = rest.trim_start();
        let end = t.find(char::is_whitespace).unwrap_or(t.len());
        fields.push(&t[..end]);
        rest = &t[end..];
    }
    (fields, rest.trim_start())
}

/// `rwsr-xr-x` -> 0o4755.
fn perm(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut m = 0;
    for (i, c) in b.iter().enumerate() {
        if !matches!(c, b'-' | b'S' | b'T') {
            m |= 1 << (8 - i);
        }
    }
    for (i, bit) in [(2, 0o4000), (5, 0o2000), (8, 0o1000)] {
        if matches!(b[i], b's' | b'S' | b't' | b'T') {
            m |= bit;
        }
    }
    m
}

#[test]
fn mksquashfs_image_reads_back_the_same_as_ours() {
    if !tool("mksquashfs") {
        eprintln!("SKIPPED: no mksquashfs (squashfs-tools) on this machine");
        return;
    }
    for (what, t) in trees() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("tree");
        t.write_to(&src).unwrap();
        let theirs = d.path().join("theirs.sqfs");
        // The flags `dtt-fwpack vendor` used before it built the image itself.
        let st = Command::new("mksquashfs")
            .arg(&src)
            .arg(&theirs)
            .args([
                "-comp",
                "xz",
                "-b",
                "131072",
                "-noappend",
                "-all-root",
                "-no-xattrs",
                "-mkfs-time",
                "0",
                "-quiet",
            ])
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "{what}: {}",
            String::from_utf8_lossy(&st.stderr)
        );
        let theirs = sqfs::read(&std::fs::read(&theirs).unwrap()).unwrap();
        let ours = sqfs::read(&sqfs::write(&t, &mut |_, _| {}).unwrap()).unwrap();
        same(what, &shape(&theirs), &shape(&t));
        same(what, &shape(&ours), &shape(&theirs));
        assert_eq!(ours, t, "{what}: ours keeps the mtimes too");
    }
}
