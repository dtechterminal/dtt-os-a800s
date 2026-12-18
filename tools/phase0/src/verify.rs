//! `verify` (plus the kernel-config listing that follows it) and `compare`.

use crate::py::{self, OMap, first_int, int10, read_text, split_ws, splitlines, strip};
use crate::{BOOT_CHAIN, KCONFIG_KEYS, PREDICTED, VOLATILE, die, file_md5, file_sha256, fmt_size};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

struct Part {
    dev: String,
    size: u64,
    erase: u64,
    name: String,
}

/// `re.match(r'\s*(mtd\d+):\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+"?([^"]*)"?', line)`
fn parse_mtd_line(line: &str) -> Option<Part> {
    fn ws(s: &str) -> Option<&str> {
        let t = s.trim_start_matches(py::is_space);
        (t.len() < s.len()).then_some(t)
    }
    fn hex(s: &str) -> Option<(u64, &str)> {
        let n = s.bytes().take_while(u8::is_ascii_hexdigit).count();
        if n == 0 {
            return None;
        }
        let v = u64::from_str_radix(&s[..n], 16)
            .unwrap_or_else(|_| panic!("number too large: {}", &s[..n]));
        Some((v, &s[n..]))
    }
    let s = line.trim_start_matches(py::is_space).strip_prefix("mtd")?;
    let digits = py::leading_digits(s);
    if digits.is_empty() {
        return None;
    }
    let dev = format!("mtd{digits}");
    let s = ws(s[digits.len()..].strip_prefix(':')?)?;
    let (size, s) = hex(s)?;
    let (erase, s) = hex(ws(s)?)?;
    let s = ws(s)?;
    let s = s.strip_prefix('"').unwrap_or(s);
    let name = s.split('"').next().unwrap_or("").to_string();
    Some(Part {
        dev,
        size,
        erase,
        name,
    })
}

fn parse_proc_mtd(text: Option<&str>) -> Vec<Part> {
    splitlines(text.unwrap_or(""))
        .into_iter()
        .filter_map(parse_mtd_line)
        .collect()
}

fn parse_sums(path: &Path) -> HashMap<String, String> {
    let mut sums = HashMap::new();
    for line in splitlines(&read_text(path).unwrap_or_default()) {
        let p = split_ws(line);
        if p.len() == 2 {
            sums.insert(p[1].to_string(), p[0].to_string());
        }
    }
    sums
}

/// `grep -H ''` output -> {path: value}.
fn parse_kv_grep(text: Option<&str>) -> HashMap<String, String> {
    let mut d = HashMap::new();
    for line in splitlines(text.unwrap_or("")) {
        if let Some((k, v)) = line.split_once(':') {
            d.insert(k.to_string(), strip(v).to_string());
        }
    }
    d
}

/// `re.sub(r"[^A-Za-z0-9_.-]", "_", name)`
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Bytes up to the end of the last eraseblock that is not all 0xFF.
fn used_extent(path: &Path, erase: u64) -> u64 {
    if erase == 0 {
        return 0;
    }
    let data = std::fs::read(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let last = data
        .chunks(erase as usize)
        .rposition(|b| b.iter().any(|&x| x != 0xff))
        .map_or(0, |i| i + 1);
    last as u64 * erase
}

/// Returns (crc ok, env) where crc ok is None for a blob shorter than 8 bytes.
fn parse_env(blob: &[u8], env_size: usize) -> (Option<bool>, HashMap<String, String>) {
    let data = &blob[..blob.len().min(env_size)];
    let mut env = HashMap::new();
    if data.len() < 8 {
        return (None, env);
    }
    let stored = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let body = &data[4..];
    let ok = crc32fast::hash(body) == stored;
    for item in body.split(|&c| c == 0) {
        if item.is_empty() {
            break;
        }
        let (k, v) = match item.iter().position(|&c| c == b'=') {
            Some(i) => (&item[..i], &item[i + 1..]),
            None => (item, &b""[..]),
        };
        env.insert(py::latin1(k), py::latin1(v));
    }
    (Some(ok), env)
}

/// One `0x[0-9a-fA-F]+|\d+` alternative group; `need_ws` when `\s+` must follow.
fn env_num(s: &str, need_ws: bool) -> Option<(&str, &str)> {
    let follows = |r: &str| !need_ws || r.starts_with(py::is_space);
    if let Some(h) = s.strip_prefix("0x") {
        let n = h.bytes().take_while(u8::is_ascii_hexdigit).count();
        if n > 0 && follows(&h[n..]) {
            return Some((&s[..n + 2], &h[n..]));
        }
    }
    let d = py::leading_digits(s);
    (!d.is_empty() && follows(&s[d.len()..])).then(|| (d, &s[d.len()..]))
}

/// `re.search(r"/dev/(mtd\d+)\s+(0x[0-9a-fA-F]+|\d+)\s+(0x[0-9a-fA-F]+|\d+)", cfg)`
fn parse_fw_env_config(cfg: &str) -> Option<(String, u64, u64)> {
    for (i, _) in cfg.match_indices("/dev/mtd") {
        let s = &cfg[i + 8..];
        let d = py::leading_digits(s);
        if d.is_empty() {
            continue;
        }
        let rest = &s[d.len()..];
        let r1 = rest.trim_start_matches(py::is_space);
        if r1.len() == rest.len() {
            continue;
        }
        let Some((a, r2)) = env_num(r1, true) else {
            continue;
        };
        let r3 = r2.trim_start_matches(py::is_space);
        let Some((b, _)) = env_num(r3, false) else {
            continue;
        };
        let int0 = |t: &str| {
            py::parse_int(t, 0)
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or_else(|| panic!("invalid literal for int() with base 0: {t:?}"))
        };
        return Some((format!("mtd{d}"), int0(a), int0(b)));
    }
    None
}

struct Manifest {
    rc: String,
    sha_file: String,
    sha_dev: String,
}

pub fn cmd_verify(outdir: &str) -> i32 {
    let mut fails: Vec<String> = Vec::new();
    let mut warns: Vec<String> = Vec::new();
    let out = Path::new(outdir);
    let info = out.join("info");
    let flash = out.join("flash");
    let parts = parse_proc_mtd(read_text(&info.join("mtd.txt")).as_deref());
    println!(
        "# Phase 0 backup verification: {}\n",
        py::norm_basename(outdir)
    );
    if parts.is_empty() {
        println!("FAIL: info/mtd.txt (copy of /proc/mtd) missing or empty");
        return 1;
    }
    let done = read_text(&out.join("DONE")).unwrap_or_default();
    if done.is_empty() || !done.contains("RESULT=PASS") {
        let what = if done.is_empty() {
            "nothing (run incomplete)"
        } else {
            strip(&done)
        };
        fails.push(format!("DONE says {what}"));
    }

    let mut manifest: HashMap<String, Manifest> = HashMap::new();
    for line in splitlines(&read_text(&flash.join("manifest.txt")).unwrap_or_default()) {
        let f = split_ws(line);
        if f.len() >= 7 {
            int10(f[2]);
            int10(f[3]);
            manifest.insert(
                f[0].to_string(),
                Manifest {
                    rc: f[4].to_string(),
                    sha_file: f[5].to_string(),
                    sha_dev: f[6].to_string(),
                },
            );
        }
    }
    let sha = parse_sums(&flash.join("SHA256SUMS"));
    let md5 = parse_sums(&flash.join("MD5SUMS"));

    println!("| mtd | name | size (/proc/mtd) | image | sha256 | md5 | re-read | used | note |");
    println!("|---|---|---|---|---|---|---|---|---|");
    let mut total: u64 = 0;
    for p in &parts {
        let (dev, name) = (&p.dev, &p.name);
        total += p.size;
        let img_name = format!("{dev}-{}.img", safe_name(name));
        let img = flash.join(&img_name);
        if !img.exists() {
            fails.push(format!("{dev} {name}: image missing"));
            println!(
                "| {dev} | {name} | {} | missing | | | | | |",
                fmt_size(p.size)
            );
            continue;
        }
        let got = std::fs::metadata(&img)
            .map(|m| m.len())
            .unwrap_or_else(|e| die(&e.to_string()));
        let size_ok = got == p.size;
        if !size_ok {
            fails.push(format!(
                "{dev} {name}: image {got} bytes, /proc/mtd says {}",
                p.size
            ));
        }
        // A missing line means the camera never hashed the image (the run
        // stopped first); that is not the same failure as a damaged copy.
        let s_col = match sha.get(&img_name) {
            None => {
                fails.push(format!(
                    "{dev} {name}: no sha256 line in SHA256SUMS (camera never hashed it)"
                ));
                "none"
            }
            Some(v) if *v == file_sha256(&img) => "ok",
            Some(_) => {
                fails.push(format!(
                    "{dev} {name}: sha256 differs from SHA256SUMS (copy damaged?)"
                ));
                "BAD"
            }
        };
        let m_col = match md5.get(&img_name) {
            None => {
                fails.push(format!("{dev} {name}: no md5 line in MD5SUMS"));
                "none"
            }
            Some(v) if *v == file_md5(&img) => "ok",
            Some(_) => {
                fails.push(format!("{dev} {name}: md5 differs from MD5SUMS"));
                "BAD"
            }
        };
        let mut reread = "?";
        if let Some(m) = manifest.get(dev) {
            if m.rc != "0" {
                fails.push(format!("{dev} {name}: dd exit status {}", m.rc));
            }
            if m.sha_file == m.sha_dev {
                reread = "same";
            } else if VOLATILE.contains(&name.as_str()) {
                reread = "changed";
                warns.push(format!(
                    "{dev} {name}: second read differs (expected for a live {name})"
                ));
            } else {
                reread = "DIFFERS";
                fails.push(format!(
                    "{dev} {name}: second read of the device differs from the image"
                ));
            }
        } else {
            warns.push(format!("{dev} {name}: no manifest line"));
        }
        let used = if size_ok {
            used_extent(&img, p.erase)
        } else {
            0
        };
        let note = if BOOT_CHAIN.contains(&name.as_str()) {
            "boot chain"
        } else {
            ""
        };
        println!(
            "| {dev} | {name} | {} | {} | {} | {} | {reread} | {} | {note} |",
            fmt_size(p.size),
            if size_ok { "ok" } else { "BAD SIZE" },
            s_col,
            m_col,
            fmt_size(used)
        );
    }
    print!("\nTotal in /proc/mtd: {total:#x} ({}). ", fmt_size(total));
    if total == 0x8000000 - 0x140000 {
        println!(
            "That is 128 MiB minus 0x140000: the CIS area (blocks 0-9) is not exposed to Linux, as predicted."
        );
    } else {
        println!("Compare with the chip size in info/dmesg.txt.");
    }

    // Predicted layout
    let names: Vec<(&str, u64)> = parts.iter().map(|p| (p.name.as_str(), p.size)).collect();
    if names == PREDICTED {
        println!("Layout matches the prediction in docs/PHASE0.md exactly.");
    } else {
        println!("Layout differs from the prediction in docs/PHASE0.md:");
        let tuple = |t: Option<&(&str, u64)>| match t {
            Some((n, s)) => format!("({}, {s})", py::repr_str(n)),
            None => "None".into(),
        };
        for i in 0..names.len().max(PREDICTED.len()) {
            let (a, b) = (names.get(i), PREDICTED.get(i));
            if a != b {
                println!("  mtd{i}: device {}  predicted {}", tuple(a), tuple(b));
            }
        }
    }

    // ECC / bad blocks
    let before = parse_kv_grep(read_text(&info.join("ecc_before.txt")).as_deref());
    let after: BTreeMap<String, String> =
        parse_kv_grep(read_text(&info.join("ecc_after.txt")).as_deref())
            .into_iter()
            .collect();
    for (k, v) in &after {
        let b = first_int(before.get(k).map(String::as_str));
        let a = first_int(Some(v));
        if let Some(a) = a.filter(|&a| a != 0)
            && (k.ends_with("bad_blocks") || b.is_some_and(|b| a != b))
        {
            let short = k.rsplit("/sys/class/mtd/").next().unwrap_or(k);
            let b = b.map_or("None".to_string(), |b| b.to_string());
            warns.push(format!("{short}: before {b} after {a}"));
        }
    }

    // U-Boot environment
    let cfg = read_text(&info.join("fw_env_config.txt")).unwrap_or_default();
    let (env_dev, env_off, env_size) = match parse_fw_env_config(&cfg) {
        Some((d, o, s)) => (Some(d), o, s),
        None => (None, 0, 0x20000),
    };
    let env_part = parts
        .iter()
        .find(|p| Some(&p.dev) == env_dev.as_ref())
        .or_else(|| parts.iter().find(|p| p.name.to_uppercase() == "ENV"));
    if let Some(ep) = env_part {
        let img = flash.join(format!("{}-{}.img", ep.dev, safe_name(&ep.name)));
        if img.exists() {
            let mut blob = Vec::new();
            let mut f = std::fs::File::open(&img)
                .unwrap_or_else(|e| die(&format!("{}: {e}", img.display())));
            f.seek(SeekFrom::Start(env_off))
                .unwrap_or_else(|e| die(&e.to_string()));
            f.take(env_size)
                .read_to_end(&mut blob)
                .unwrap_or_else(|e| die(&e.to_string()));
            let (ok, env) = parse_env(&blob, env_size as usize);
            let ok = ok == Some(true);
            println!(
                "\nU-Boot environment in {} ({}), size {env_size:#x}: CRC {}",
                ep.dev,
                ep.name,
                if ok { "ok" } else { "BAD" }
            );
            if !ok {
                warns.push("U-Boot env CRC does not match (wrong size/offset in fw_env.config, or redundant env)".into());
            }
            for k in [
                "PackTime",
                "forceupd",
                "SdUpgradeImage",
                "ApkUpdStatus",
                "bootcmd",
                "bootargs",
                "mtdparts",
            ] {
                if let Some(v) = env.get(k) {
                    println!("- `{k}` = `{v}`");
                }
            }
        }
    }

    // UBI volumes
    let ubi = read_text(&flash.join("ubi_manifest.txt")).unwrap_or_default();
    if !ubi.is_empty() {
        println!("\nUBI volumes (vol name data_bytes image_bytes rc sha256):");
        for line in splitlines(&ubi) {
            let f = split_ws(line);
            println!("- {}", f[..f.len().min(5)].join(" "));
            if f.len() >= 6 {
                let img = flash.join(format!("ubivol-{}-{}.img", f[0], f[1]));
                if img.exists() && file_sha256(&img) != f[5] {
                    fails.push(format!("UBI volume {} {}: sha256 mismatch", f[0], f[1]));
                }
                if f[4] != "0" {
                    fails.push(format!(
                        "UBI volume {} {}: dd exit status {}",
                        f[0], f[1], f[4]
                    ));
                }
            }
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

pub fn kconfig_summary(outdir: &str) {
    let p = Path::new(outdir).join("info").join("config.gz");
    if !p.exists() {
        return;
    }
    let raw = std::fs::read(&p).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
    let mut text = Vec::new();
    if !raw.is_empty()
        && flate2::read::MultiGzDecoder::new(&raw[..])
            .read_to_end(&mut text)
            .is_err()
    {
        return;
    }
    let text = py::latin1(&text);
    println!("\nKernel config (from /proc/config.gz):");
    for k in KCONFIG_KEYS {
        let set = format!("{k}=");
        let unset = format!("# {k} is not set");
        match text
            .split('\n')
            .find(|l| l.starts_with(&set) || *l == unset)
        {
            Some(l) => println!("- {l}"),
            None => println!("- {k} (absent)"),
        }
    }
}

/// name -> (dev, sha256 of the image)
fn load_manifest(outdir: &str) -> OMap<String, (String, String)> {
    let mut m = OMap::default();
    let path = Path::new(outdir).join("flash").join("manifest.txt");
    for line in splitlines(&read_text(&path).unwrap_or_default()) {
        let f = split_ws(line);
        if f.len() >= 7 {
            int10(f[3]);
            m.insert(f[1].to_string(), (f[0].to_string(), f[5].to_string()));
        }
    }
    m
}

pub fn cmd_compare(a: &str, b: &str) -> i32 {
    let (ma, mb) = (load_manifest(a), load_manifest(b));
    if ma.is_empty() || mb.is_empty() {
        println!("FAIL: both folders need flash/manifest.txt (backup mode)");
        return 1;
    }
    println!("| partition | before | after | result |");
    println!("|---|---|---|---|");
    let mut unexpected = 0;
    let names: Vec<&String> = ma
        .keys()
        .chain(mb.keys().filter(|n| !ma.contains(n)))
        .collect();
    for name in names {
        let (x, y) = (ma.get(name), mb.get(name));
        let res = match (x, y) {
            (Some(x), Some(y)) if x.1 == y.1 => "identical",
            (Some(_), Some(_)) if VOLATILE.contains(&name.as_str()) || name == "MISC" => {
                "changed (expected: written at runtime or by every update)"
            }
            (Some(_), Some(_)) => {
                unexpected += 1;
                "CHANGED"
            }
            _ => {
                unexpected += 1;
                "only in one backup"
            }
        };
        let short = |t: Option<&(String, String)>| {
            t.map_or("-".to_string(), |t| t.1.chars().take(12).collect())
        };
        println!("| {name} | {} | {} | {res} |", short(x), short(y));
    }
    println!(
        "\n{unexpected} unexpected difference(s). After re-flashing the same image, boot chain, KERNEL, RECOVERY, rootfs and customer should be identical."
    );
    i32::from(unexpected > 0)
}
