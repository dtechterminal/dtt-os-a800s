//! `fwcheck`: integrity of an SD update image (FW_DR2800.bin).

use crate::py::{self, read_text, split_ws, strip};
use crate::{die, file_sha256};
use md5::{Digest, Md5};
use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Case-insensitive ASCII prefix (the script regexes use `re.I`).
fn eat_ci<'a>(s: &'a str, lit: &str) -> Option<&'a str> {
    let head = s.get(..lit.len())?;
    head.eq_ignore_ascii_case(lit).then(|| &s[lit.len()..])
}

/// `0x[0-9a-f]+` under `re.I`.
fn hex0x(s: &str) -> Option<(&str, &str)> {
    let r = eat_ci(s, "0x")?;
    let n = r.bytes().take_while(u8::is_ascii_hexdigit).count();
    (n > 0).then(|| (&s[..n + 2], &r[n..]))
}

/// `re.match(r"fatload mmc 0 (0x[0-9a-f]+) \$\(SdUpgradeImage\) (0x[0-9a-f]+) (0x[0-9a-f]+)", line, re.I)`
/// Returns the size and offset groups.
pub fn fatload(line: &str) -> Option<(u128, u128)> {
    let s = eat_ci(line, "fatload mmc 0 ")?;
    let (_, s) = hex0x(s)?;
    let s = eat_ci(s, " $(SdUpgradeImage) ")?;
    let (size, s) = hex0x(s)?;
    let s = eat_ci(s, " ")?;
    let (off, _) = hex0x(s)?;
    let int16 = |t: &str| {
        u128::try_from(py::parse_int(t, 16).unwrap_or_else(|| panic!("number too large: {t}")))
            .expect("unsigned")
    };
    Some((int16(size), int16(off)))
}

/// `re.match(r"# File Partition: (\S+)", line)`
pub fn file_partition(line: &str) -> Option<&str> {
    let r = line.strip_prefix("# File Partition: ")?;
    let n: usize = r
        .chars()
        .take_while(|&c| !py::is_space(c))
        .map(char::len_utf8)
        .sum();
    (n > 0).then(|| &r[..n])
}

/// `re.search(r"MYMD5=([0-9a-fA-F]{32}) FILE_SIZE=(\d+)", t)`
fn trailer(t: &str) -> Option<(String, u128)> {
    for (i, _) in t.match_indices("MYMD5=") {
        let r = &t[i + 6..];
        let Some(h) = r.get(..32) else { continue };
        if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let Some(r) = r[32..].strip_prefix(" FILE_SIZE=") else {
            continue;
        };
        let d = py::leading_digits(r);
        if d.is_empty() {
            continue;
        }
        return Some((
            h.to_ascii_lowercase(),
            d.parse()
                .unwrap_or_else(|_| panic!("number too large: {d}")),
        ));
    }
    None
}

/// The n-th whitespace-separated word, or a stop like Python's IndexError.
fn word(l: &str, n: usize) -> String {
    split_ws(l)
        .get(n)
        .unwrap_or_else(|| panic!("list index out of range: {l:?}"))
        .to_string()
}

pub fn cmd_fwcheck(path: &str, envdir: Option<&str>) -> i32 {
    let mut fails: Vec<String> = Vec::new();
    let mut warns: Vec<String> = Vec::new();
    let mut f = std::fs::File::open(path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
    let size = f
        .metadata()
        .map(|m| m.len())
        .unwrap_or_else(|e| die(&format!("{path}: {e}")));
    let mut head = Vec::new();
    let mut tail = Vec::new();
    let io = |e: std::io::Error| -> ! { die(&format!("{path}: {e}")) };
    (&mut f)
        .take(0x4000)
        .read_to_end(&mut head)
        .unwrap_or_else(|e| io(e));
    f.seek(SeekFrom::Start(size.saturating_sub(4096)))
        .unwrap_or_else(|e| io(e));
    f.read_to_end(&mut tail).unwrap_or_else(|e| io(e));
    let end = head.iter().position(|&c| c == b'%').unwrap_or(head.len());
    let script = py::latin1(&head[..end]);

    // re.match(r"#PackTime (\d+),(\w+)", script)
    let hdr = script.strip_prefix("#PackTime ").and_then(|r| {
        let d = py::leading_digits(r);
        let w = r[d.len()..].strip_prefix(',')?;
        let n: usize = w
            .chars()
            .take_while(|&c| c.is_alphanumeric() || c == '_')
            .map(char::len_utf8)
            .sum();
        (!d.is_empty() && n > 0).then(|| (d.to_string(), w[..n].to_string()))
    });
    let Some((packtime, flash)) = hdr else {
        println!("FAIL: no '#PackTime …' update-script header: not an A800S SD update image");
        return 1;
    };
    println!(
        "Image: {}, {size} bytes, PackTime {packtime}, flash type {flash}",
        py::basename(path)
    );
    if flash != "spinand" {
        fails.push(format!("flash type {flash}, the A800S is spinand"));
    }
    let mut parts: Vec<(String, u128, Vec<String>)> = Vec::new();
    for line in py::splitlines(&script) {
        if let Some(name) = file_partition(line) {
            parts.push((name.to_string(), 0, Vec::new()));
            continue;
        }
        if let Some(last) = parts.last_mut() {
            if let Some((n, off)) = fatload(line) {
                last.1 += n;
                if n + off > u128::from(size) {
                    fails.push(format!("{}: payload runs past the end of the file", last.0));
                }
            }
            last.2.push(strip(line).to_string());
        }
    }
    println!("\n| section | bytes | writes |");
    println!("|---|---|---|");
    for (name, n, lines) in &parts {
        let mut tgt: BTreeSet<String> = BTreeSet::new();
        for w in lines {
            if w.starts_with("nand erase.part") {
                tgt.insert(word(w, 2));
            } else if w.starts_with("nand write.e") {
                tgt.insert(word(w, 3));
            }
        }
        tgt.remove("UBI");
        let mut all: Vec<String> = tgt.into_iter().collect();
        if lines.iter().any(|l| l.starts_with("writecis")) {
            all.push("CIS".into());
        }
        all.extend(
            lines
                .iter()
                .filter(|l| l.starts_with("ubi write"))
                .map(|l| format!("UBI volume {}", word(l, 3))),
        );
        all.extend(
            lines
                .iter()
                .filter(|l| l.starts_with("ubi create"))
                .map(|l| format!("creates UBI volume {}", word(l, 2))),
        );
        if lines.iter().any(|l| l.contains("nand erase.part UBI")) {
            all.push("ERASES all of UBI".into());
        }
        if lines.iter().any(|l| l.starts_with("saveenv")) {
            all.push("U-Boot env (saveenv)".into());
        }
        println!("| {name} | {n} | {} |", all.join(", "));
    }
    let bc: Vec<&str> = parts
        .iter()
        .map(|p| p.0.as_str())
        .filter(|n| ["cis.es", "ipl.es", "ipl_cust.es", "uboot.es"].contains(n))
        .collect();
    if !bc.is_empty() {
        warns.push(format!(
            "this image rewrites the boot chain ({}); a power cut during those writes is not SD-recoverable",
            bc.join(", ")
        ));
    }

    match trailer(&py::latin1(&tail)) {
        None => fails.push("no 'MYMD5=… FILE_SIZE=…' trailer (U-Boot rejects it unless SKIPMD5.txt is on the card)".into()),
        Some((want, n)) => {
            let mut h = Md5::new();
            f.seek(SeekFrom::Start(0)).unwrap_or_else(|e| io(e));
            let mut left = n;
            let mut buf = vec![0u8; 1 << 20];
            while left > 0 {
                let k = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                let got = f.read(&mut buf[..k]).unwrap_or_else(|e| io(e));
                if got == 0 {
                    break;
                }
                h.update(&buf[..got]);
                left -= got as u128;
            }
            let got = py::hex(&h.finalize());
            println!(
                "\nTrailer: MYMD5={want} FILE_SIZE={n}; computed md5 of first {n} bytes = {got}: {}",
                if got == want { "ok" } else { "MISMATCH" }
            );
            if got != want {
                fails.push("MD5 trailer mismatch: the file is damaged".into());
            }
        }
    }
    println!("sha256 of the whole file: {}", file_sha256(Path::new(path)));

    if let Some(envdir) = envdir {
        let pe =
            read_text(&Path::new(envdir).join("info").join("fw_printenv.txt")).unwrap_or_default();
        let installed = pe.split('\n').find_map(|l| {
            let d = py::leading_digits(l.strip_prefix("PackTime=")?);
            (!d.is_empty()).then_some(d)
        });
        match installed {
            None => warns.push("no PackTime in info/fw_printenv.txt; cannot confirm this is the installed image".into()),
            Some(p) if p == packtime => {
                println!("Installed PackTime (fw_printenv) {p} = image PackTime: same build as installed.")
            }
            Some(p) => fails.push(format!(
                "installed PackTime {p} differs from image PackTime {packtime}: not the installed build"
            )),
        }
    }
    for w in &warns {
        println!("WARN: {w}");
    }
    for e in &fails {
        println!("FAIL: {e}");
    }
    println!(
        "\nRESULT: {}",
        if fails.is_empty() { "PASS" } else { "FAIL" }
    );
    i32::from(!fails.is_empty())
}
