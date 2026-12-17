//! Firmware analysis helpers for the A800S research (see README.md).
//!
//! Inputs are vendor firmware files kept outside the repository; treat them as
//! untrusted. Output text matches the former Python scripts.

mod elf;

use capstone::arch::BuildsCapstone;
use capstone::arch::arm::ArchMode;
use capstone::{Capstone, Insn};
use elf::{Elf, STT_FUNC};
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::process::ExitCode;

const USAGE: &str = "\
usage: fwtool COMMAND ARGS...

  fwtool split FW_DR2800.bin OUTDIR      split an official image into its partition payloads
  fwtool sym   LIB.so 0xADDR...          name the function that contains each address
  fwtool plt   LIB.so SYMBOL...          resolve PLT stubs and list call sites of the symbols
  fwtool xref  LIB.so STRING...          find Thumb code that loads the strings (ldr/add-pc pairs)
  fwtool da    LIB.so 0xADDR N [BACK]    disassemble N Thumb instructions from ADDR-BACK, annotated

Run from the repository: cargo run --release -p fwtool -- COMMAND ...";

/// Stop with exit status 1, as an uncaught Python exception did.
fn die(msg: &str) -> ! {
    let _ = std::io::stdout().flush();
    eprintln!("fwtool: error: {msg}");
    std::process::exit(1);
}

/// Buffered stdout; a closed pipe ends the program.
struct Out(BufWriter<std::io::StdoutLock<'static>>);

impl Out {
    fn new() -> Out {
        Out(BufWriter::new(std::io::stdout().lock()))
    }
    fn line(&mut self, s: impl AsRef<str>) {
        if writeln!(self.0, "{}", s.as_ref()).is_err() {
            std::process::exit(1);
        }
    }
}

impl Drop for Out {
    fn drop(&mut self) {
        let _ = self.0.flush();
    }
}

/// `str.isspace()`.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `str.splitlines()`.
fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            out.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' && matches!(it.peek(), Some(&(_, '\n'))) {
                it.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `int(s, base)` for bases 0, 10 and 16 (sign, `0x` prefix, `_` between digits).
fn parse_int(s: &str, base: u32) -> Option<i128> {
    let s = s.trim_matches(is_space);
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let lower = s.to_ascii_lowercase();
    let (radix, body) = if (base == 16 || base == 0) && lower.starts_with("0x") {
        let b = &s[2..];
        (16, b.strip_prefix('_').unwrap_or(b))
    } else if base == 0 && (lower.starts_with("0o") || lower.starts_with("0b")) {
        let b = &s[2..];
        (
            if lower.starts_with("0o") { 8 } else { 2 },
            b.strip_prefix('_').unwrap_or(b),
        )
    } else {
        (if base == 0 { 10 } else { base }, s)
    };
    if body.is_empty()
        || body.starts_with(['_', '+', '-'])
        || body.ends_with('_')
        || body.contains("__")
    {
        return None;
    }
    let digits: String = body.chars().filter(|&c| c != '_').collect();
    if base == 0
        && radix == 10
        && digits.len() > 1
        && digits.starts_with('0')
        && digits.bytes().any(|c| c != b'0')
    {
        return None;
    }
    let v = i128::from_str_radix(&digits, radix).ok()?;
    Some(if neg { -v } else { v })
}

fn int_arg(s: &str, base: u32) -> i128 {
    parse_int(s, base).unwrap_or_else(|| {
        die(&format!(
            "invalid literal for int() with base {base}: {s:?}"
        ))
    })
}

/// `hex(v)`.
fn py_hex(v: i128) -> String {
    if v < 0 {
        format!("-{:#x}", -v)
    } else {
        format!("{v:#x}")
    }
}

/// `repr(str)`.
fn repr_str(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c if c.is_control() || c == '\u{ad}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// `repr(dict)` of `{hex(addr): name}` pairs.
fn repr_dict<'a>(items: impl Iterator<Item = (String, &'a str)>) -> String {
    let body: Vec<String> = items
        .map(|(k, v)| format!("{}: {}", repr_str(&k), repr_str(v)))
        .collect();
    format!("{{{}}}", body.join(", "))
}

/// Insertion-ordered map with Python dict semantics (first position, last value).
struct OMap<K, V> {
    keys: Vec<K>,
    map: HashMap<K, V>,
}

impl<K: Eq + std::hash::Hash + Clone, V> OMap<K, V> {
    fn new() -> Self {
        OMap {
            keys: Vec::new(),
            map: HashMap::new(),
        }
    }
    fn insert(&mut self, k: K, v: V) {
        if self.map.insert(k.clone(), v).is_none() {
            self.keys.push(k);
        }
    }
    fn get(&self, k: &K) -> Option<&V> {
        self.map.get(k)
    }
    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.keys.iter().map(|k| (k, &self.map[k]))
    }
    fn len(&self) -> usize {
        self.keys.len()
    }
}

fn eat_ci<'a>(s: &'a str, lit: &str) -> Option<&'a str> {
    let head = s.get(..lit.len())?;
    head.eq_ignore_ascii_case(lit).then(|| &s[lit.len()..])
}

fn hex0x(s: &str) -> Option<(&str, &str)> {
    let r = eat_ci(s, "0x")?;
    let n = r.bytes().take_while(u8::is_ascii_hexdigit).count();
    (n > 0).then(|| (&s[..n + 2], &r[n..]))
}

/// `re.match(r'fatload mmc 0 (0x[0-9a-f]+) \$\(SdUpgradeImage\) (0x[0-9a-f]+) (0x[0-9a-f]+)', line, re.I)`
/// -> (size, offset).
fn fatload(line: &str) -> Option<(u128, u128)> {
    let s = eat_ci(line, "fatload mmc 0 ")?;
    let (_, s) = hex0x(s)?;
    let s = eat_ci(s, " $(SdUpgradeImage) ")?;
    let (size, s) = hex0x(s)?;
    let (off, _) = hex0x(eat_ci(s, " ")?)?;
    let v = |t: &str| u128::try_from(int_arg(t, 16)).unwrap_or_else(|_| die("negative size"));
    Some((v(size), v(off)))
}

/// `re.match(r'# File Partition: (\S+)', line)`
fn file_partition(line: &str) -> Option<&str> {
    let r = line.strip_prefix("# File Partition: ")?;
    let n: usize = r
        .chars()
        .take_while(|&c| !is_space(c))
        .map(char::len_utf8)
        .sum();
    (n > 0).then(|| &r[..n])
}

fn cmd_split(src: &str, outdir: &str) {
    let data = std::fs::read(src).unwrap_or_else(|e| die(&format!("{src}: {e}")));
    let head = &data[..data.len().min(0x4000)];
    let end = head.iter().position(|&c| c == b'%').unwrap_or(head.len());
    let hdr: String = head[..end].iter().map(|&c| c as char).collect();
    std::fs::create_dir_all(outdir).unwrap_or_else(|e| die(&format!("{outdir}: {e}")));
    let lines = splitlines(&hdr);
    let mut out = Out::new();
    out.line(
        lines
            .first()
            .unwrap_or_else(|| die("no update-script header")),
    );
    let mut part: Option<&str> = None;
    let mut idx: HashMap<&str, usize> = HashMap::new();
    for line in &lines {
        if let Some(p) = file_partition(line) {
            part = Some(p);
            continue;
        }
        let (Some((size, off)), Some(part)) = (fatload(line), part) else {
            continue;
        };
        let n = idx.entry(part).or_insert(0);
        let name = if *n == 0 {
            part.to_string()
        } else {
            format!("{part}.{n}")
        };
        *n += 1;
        // Untrusted header: never write outside OUTDIR.
        if name.contains(['/', '\\', '\0']) || name == ".." || name == "." {
            die(&format!("refusing partition name {}", repr_str(&name)));
        }
        let len = data.len() as u128;
        let blob = &data[off.min(len) as usize..off.saturating_add(size).min(len) as usize];
        let path = std::path::Path::new(outdir).join(&name);
        std::fs::write(&path, blob).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
        let md5: String = Md5::digest(blob)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        out.line(format!(
            "{name:22} off=0x{off:08x} size=0x{size:08x} md5={md5}"
        ));
    }
}

fn load(path: &str) -> Elf {
    Elf::load(path).unwrap_or_else(|e| die(&e))
}

fn cs(mode: ArchMode, skipdata: bool) -> Capstone {
    let mut cs = Capstone::new()
        .arm()
        .mode(mode)
        .build()
        .unwrap_or_else(|e| die(&e.to_string()));
    if skipdata {
        cs.set_skipdata(true)
            .unwrap_or_else(|e| die(&e.to_string()));
    }
    cs
}

fn mn<'a>(i: &'a Insn<'a>) -> &'a str {
    i.mnemonic().unwrap_or("")
}

fn ops<'a>(i: &'a Insn<'a>) -> &'a str {
    i.op_str().unwrap_or("")
}

/// `s.split(sep)[n]`, None for Python's IndexError.
fn field(s: &str, sep: char, n: usize) -> Option<&str> {
    s.split(sep).nth(n)
}

/// `int(op_str.split('#')[1].rstrip(']!'), 16)`
fn pc_imm(op_str: &str) -> Option<i128> {
    parse_int(field(op_str, '#', 1)?.trim_end_matches([']', '!']), 16)
}

/// Function symbols: address (Thumb bit cleared) -> name, last one wins.
fn func_syms(e: &Elf) -> OMap<u64, String> {
    let mut syms = OMap::new();
    for s in e.all_symbols() {
        if s.value != 0 && s.kind == STT_FUNC {
            syms.insert(s.value & !1, s.name.clone());
        }
    }
    syms
}

fn cmd_sym(path: &str, addrs: &[String]) {
    let e = load(path);
    let mut syms: Vec<(u64, u64, &str)> = e
        .all_symbols()
        .filter(|s| s.kind == STT_FUNC && s.value != 0)
        .map(|s| (s.value & !1, s.size, s.name.as_str()))
        .collect();
    syms.sort();
    let mut out = Out::new();
    for a in addrs {
        let a = int_arg(a, 16);
        let best = syms
            .iter()
            .rfind(|s| (s.0 as i128) <= a && a < s.0 as i128 + s.1.max(1) as i128)
            .map_or("?", |s| s.2);
        out.line(format!("{} {best}", py_hex(a)));
    }
}

/// `rimm()` from plt.py: the rotated immediate of `add ip, pc|ip, #v[, #rot]`.
fn rimm(s: &str) -> Option<i128> {
    let parts: Vec<i128> = s
        .split(',')
        .skip(2)
        .map(|x| parse_int(x.trim_matches(is_space).trim_start_matches('#'), 0))
        .collect::<Option<_>>()?;
    let v = *parts.first()?;
    let rot = parts.get(1).copied().unwrap_or(0);
    if rot == 0 {
        return Some(v);
    }
    if !(0..=32).contains(&rot) || v.unsigned_abs() >= 1 << 64 {
        return None;
    }
    Some(((v >> rot) | (v << (32 - rot))) & 0xffff_ffff)
}

fn cmd_plt(path: &str, want: &[String]) {
    let e = load(path);
    let plt = e.section(".plt").unwrap_or_else(|| die("no .plt section"));
    let rel = e
        .section(".rel.plt")
        .unwrap_or_else(|| die("no .rel.plt section"));
    let rel_idx = e
        .sections
        .iter()
        .position(|s| std::ptr::eq(s, rel))
        .expect("section");
    let ds = e
        .symtabs
        .get(rel.link as usize)
        .and_then(Option::as_ref)
        .unwrap_or_else(|| die("bad .rel.plt link"));
    let mut got: HashMap<u64, &str> = HashMap::new();
    for &(off, sym) in e.rels[rel_idx]
        .as_deref()
        .unwrap_or_else(|| die(".rel.plt is not SHT_REL"))
    {
        let s = ds
            .get(sym as usize)
            .unwrap_or_else(|| die("relocation symbol out of range"));
        got.insert(off, &s.name);
    }
    let md = cs(ArchMode::Arm, false);
    let mut pltmap: OMap<u64, &str> = OMap::new();
    let (so, sa) = (plt.offset as usize, plt.addr);
    let mut off = 0u64;
    while (off as i128) < plt.size as i128 - 8 {
        let a = (so + off as usize).min(e.data.len());
        let b = (so + off as usize + 12).min(e.data.len());
        if let Ok(ins) = md.disasm_all(&e.data[a..b], sa + off) {
            let ins: Vec<&Insn> = ins.iter().collect();
            if ins.len() == 3 && ops(ins[0]).starts_with("ip, pc") && mn(ins[2]) == "ldr" {
                let g = (|| {
                    Some(
                        ins[0].address() as i128
                            + 8
                            + rimm(ops(ins[0]))?
                            + rimm(ops(ins[1]))?
                            + pc_imm(ops(ins[2]))?,
                    )
                })();
                if let Some(name) = g
                    .and_then(|g| u64::try_from(g).ok())
                    .and_then(|g| got.get(&g))
                {
                    pltmap.insert(sa + off, *name);
                }
            }
        }
        off += 4;
    }
    let syms = func_syms(&e);
    let wanted = |n: &str| want.iter().any(|w| w == n);
    let mut tmap: OMap<u64, &str> = OMap::new();
    for (&k, &v) in pltmap.iter().filter(|(_, v)| wanted(v)) {
        tmap.insert(k, v);
    }
    for (&k, v) in syms.iter().filter(|(_, v)| wanted(v)) {
        tmap.insert(k, v.as_str());
    }
    let mut out = Out::new();
    out.line(format!(
        "{} {}",
        pltmap.len(),
        repr_dict(tmap.iter().map(|(k, v)| (py_hex(*k as i128), *v)))
    ));
    let mut fl: Vec<u64> = syms.keys.clone();
    fl.sort_unstable();
    let text = e
        .section(".text")
        .unwrap_or_else(|| die("no .text section"));
    let mt = cs(ArchMode::Thumb, true);
    let mut iter = mt
        .disasm_iter(e.bytes(text), text.addr)
        .unwrap_or_else(|err| die(&err.to_string()));
    while let Some(i) = iter.next() {
        let (m, o) = (mn(&i), ops(&i));
        if (m == "bl" || m == "blx") && o.starts_with('#') {
            let target = int_arg(&o[1..], 16);
            let Some(name) = u64::try_from(target).ok().and_then(|t| tmap.get(&t)) else {
                continue;
            };
            let a = i.address();
            let k = fl.partition_point(|&x| x <= a);
            let f = if k == 0 {
                *fl.last().unwrap_or_else(|| die("no function symbols"))
            } else {
                fl[k - 1]
            };
            let fname = syms.get(&f).map_or("", String::as_str);
            out.line(format!("{a:#x} in {fname}@{f:#x} -> {name}"));
        }
    }
}

fn cmd_xref(path: &str, needles: &[String]) {
    let e = load(path);
    let data = &e.data;
    // Keys are virtual addresses; None when the string is not in a PT_LOAD segment
    // (the Python script stopped with a TypeError there).
    let mut targets: OMap<Option<u64>, String> = OMap::new();
    for n in needles {
        let mut pat = n.as_bytes().to_vec();
        pat.push(0);
        let mut from = 0;
        while let Some(i) = find(data, &pat, from) {
            let s = data[..i].iter().rposition(|&c| c == 0).map_or(0, |p| p + 1);
            targets.insert(
                e.off2va(s),
                String::from_utf8_lossy(&data[s..(i + n.chars().count()).max(s)]).into_owned(),
            );
            from = i + 1;
        }
    }
    let mut out = Out::new();
    let key = |k: &Option<u64>| k.map_or("None".to_string(), |v| py_hex(v as i128));
    out.line(repr_dict(targets.iter().map(|(k, v)| (key(k), v.as_str()))));
    let text = e
        .section(".text")
        .unwrap_or_else(|| die("no .text section"));
    let md = cs(ArchMode::Thumb, true);
    let mut ldr: HashMap<String, (u64, u64)> = HashMap::new();
    let mut iter = md
        .disasm_iter(e.bytes(text), text.addr)
        .unwrap_or_else(|err| die(&err.to_string()));
    while let Some(i) = iter.next() {
        let (m, o, addr) = (mn(&i), ops(&i), i.address());
        if m.starts_with("ldr") && o.contains("[pc") && o.contains('#') {
            let imm = pc_imm(o).unwrap_or_else(|| die(&format!("cannot parse {o:?}")));
            if imm < 0 {
                continue;
            }
            let la = ((addr as i128 + 4) & !3) + imm;
            let Some(lo) = e.va2off(la) else { continue };
            ldr.insert(
                field(o, ',', 0).unwrap_or("").to_string(),
                (addr, e.le32(lo)),
            );
        } else if m == "add" && o.ends_with(", pc") {
            let r = field(o, ',', 0).unwrap_or("");
            if let Some(&(la, v)) = ldr.get(r)
                && (addr as i128) - (la as i128) < 40
            {
                let t = (v + addr + 4) & 0xffff_ffff;
                if let Some(s) = targets.get(&Some(t)) {
                    out.line(format!("xref {addr:#x} -> {s}"));
                }
            }
        }
    }
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn cmd_da(path: &str, addr: &str, n: &str, back: Option<&String>) {
    let a = int_arg(addr, 16);
    let n = int_arg(n, 10);
    let back = back.map_or(0, |b| int_arg(b, 10));
    let e = load(path);
    let data = &e.data;
    // cstr(): a short printable C string at a virtual address.
    let cstr = |v: u64| -> Option<String> {
        let o = e.va2off(v as i128)?;
        let end = find(data, b"\0", o).unwrap_or(data.len().saturating_sub(1));
        let t = data.get(o..end).unwrap_or_default();
        let ok = 2 < t.len()
            && t.len() < 90
            && t.iter()
                .all(|&c| (32..127).contains(&c) || c == 9 || c == 10);
        ok.then(|| t.iter().map(|&c| c as char).collect())
    };
    let mut syms: HashMap<u64, &str> = HashMap::new();
    for s in e.all_symbols() {
        if s.value != 0 {
            syms.insert(s.value & !1, &s.name);
        }
    }
    let md = cs(ArchMode::Thumb, false);
    let start = a - back;
    let o = e.va2off(start).unwrap_or_else(|| {
        die(&format!(
            "address {} is not in a loaded segment",
            py_hex(start)
        ))
    });
    let end = (o as i128 + n * 4).clamp(o as i128, data.len() as i128) as usize;
    let code = data.get(o..end).unwrap_or_default();
    let start = u64::try_from(start).unwrap_or_else(|_| die("negative address"));
    let mut lit: HashMap<String, u64> = HashMap::new();
    let mut out = Out::new();
    let mut iter = md
        .disasm_iter(code, start)
        .unwrap_or_else(|err| die(&err.to_string()));
    while let Some(i) = iter.next() {
        let (m, ops, addr) = (mn(&i), ops(&i), i.address());
        if let Some(name) = syms.get(&addr) {
            out.line(format!("<{name}>"));
        }
        let mut c = String::new();
        if m.starts_with("ldr") && ops.contains("[pc") && ops.contains('#') {
            let imm = pc_imm(ops).unwrap_or_else(|| die(&format!("cannot parse {ops:?}")));
            let la = ((addr as i128 + 4) & !3) + imm;
            if let Some(lo) = e.va2off(la) {
                let v = e.le32(lo);
                lit.insert(field(ops, ',', 0).unwrap_or("").to_string(), v);
                c = format!(" ; ={v:#x}");
            }
        }
        if m == "add"
            && ops.ends_with(", pc")
            && let Some(&v) = lit.get(field(ops, ',', 0).unwrap_or(""))
        {
            let t = (v + addr + 4) & 0xffff_ffff;
            c = match cstr(t) {
                Some(s) => format!(" ; -> {t:#x} {}", repr_str(&s)),
                None => format!(" ; -> {t:#x}"),
            };
        }
        if (m == "bl" || m == "blx" || m == "b.w") && ops.contains('#') {
            let t = int_arg(field(ops, '#', 1).unwrap_or(""), 16);
            let name = u64::try_from(t)
                .ok()
                .and_then(|t| syms.get(&t))
                .copied()
                .unwrap_or("");
            c = format!(" ; {name}");
        }
        out.line(format!("{addr:08x} {m:8} {ops}{c}"));
    }
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "internal error".into());
        die(&msg);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["-h" | "--help", ..] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["split", src, outdir] => cmd_split(src, outdir),
        ["sym", lib, ..] => cmd_sym(lib, &args[2..]),
        ["plt", lib, ..] => cmd_plt(lib, &args[2..]),
        ["xref", lib, ..] => cmd_xref(lib, &args[2..]),
        ["da", lib, addr, n] => cmd_da(lib, addr, n, None),
        ["da", lib, addr, n, back] => cmd_da(lib, addr, n, Some(&back.to_string())),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
