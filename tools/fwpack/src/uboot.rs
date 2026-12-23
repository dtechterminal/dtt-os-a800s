//! The camera's U-Boot command line, as far as our scripts depend on it: the limits and
//! behaviour of U-Boot 2015.01's simple parser (`common/cli_simple.c`, no hush) and of
//! `env export -t` / `env import -t` (`common/cmd_nvedit.c`, `lib/hashtable.c`), written from
//! those sources and the camera's live 2.2.31ww U-Boot (`kernel-trial/ana2/uboot.bin`, load
//! base 0x23e00000).
//!
//! - `CONFIG_SYS_CBSIZE` is 512: `cli_simple_run_command` refuses a command string of 512 bytes
//!   or more ("## Command too long!", `cmp r0, #0x200` at 0x23e120ac), and that includes the
//!   value `run` executes. Each `;`-token is expanded into a 512-byte buffer and silently cut to
//!   511 bytes ([`process_macros`]).
//! - The vendor `bootm` path appends ` Acc=0` and ` gsnr=0 upd=0` to `bootargs`, each time
//!   by `strcpy`ing `bootargs` into a 516-byte stack buffer (`SetAccBootArgs` 0x23e14638,
//!   `SetGsnrBootArgs` 0x23e14734, `sub sp, sp, #0x224`, buffer at sp+0x20) and `strcat`ing:
//!   longer `bootargs` overrun the stack. So `bootargs` must stay within
//!   [`VENDOR_BOOTARGS_MAX`] = 516 - 1 (NUL) - 6 - 13 = 496 bytes. Stock's are 489.
//! - `env export -t [-s size] addr var…` writes `var=value\n` per variable (sorted, `\` and
//!   newline escaped with `\`) and a NUL; with `-s` it zeroes `size` bytes first. A variable
//!   that does not exist writes nothing. `env import -t addr size` (no `-d`: that clears the
//!   whole environment first) adds every `name=value` line of those bytes up to the first NUL;
//!   `name=` or `name` alone deletes `name`.
//!
//! `tools/emu`'s U-Boot model and the updater's test simulator run commands with these
//! functions; [`length_problems`] is `dtt-fwpack check`'s length check.

use std::collections::BTreeMap;

pub type Env = BTreeMap<String, String>;

/// `CONFIG_SYS_CBSIZE` of the camera's U-Boot.
pub const CBSIZE: usize = 512;
/// What our scripts allow themselves for any command string or expanded token: 32 bytes
/// under what U-Boot takes.
pub const TOKEN_MAX: usize = 480;
/// The longest `bootargs` the vendor `bootm` survives (module doc).
pub const VENDOR_BOOTARGS_MAX: usize = 496;
/// What the vendor `bootm` appends (as `/proc/cmdline` shows on stock firmware).
pub const VENDOR_APPEND: &str = " Acc=0 gsnr=0 upd=0";

/// `cli_simple_run_command`'s separator pass: the `;`-tokens of a command string. A `'`
/// not preceded by `\` toggles quoting; a `;` outside quotes, not escaped and not first,
/// ends a token. Quotes and escapes stay in the token ([`process_macros`] removes them).
pub fn tokens(cmd: &str) -> Vec<String> {
    let b = cmd.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    while start < b.len() {
        let mut inquotes = false;
        let mut sep = start;
        while sep < b.len() {
            let prev = if sep > 0 { b[sep - 1] } else { 0 };
            if b[sep] == b'\'' && prev != b'\\' {
                inquotes = !inquotes;
            }
            if !inquotes && b[sep] == b';' && sep != start && prev != b'\\' {
                break;
            }
            sep += 1;
        }
        out.push(String::from_utf8_lossy(&b[start..sep]).into_owned());
        start = if sep < b.len() { sep + 1 } else { sep };
    }
    out
}

/// `cli_simple_process_macros`: expands `$(name)` and `${name}`, drops one level of `\`
/// escapes and the single quotes (no expansion between them), into a [`CBSIZE`] buffer.
/// Returns the result and whether it was cut to `CBSIZE - 1` bytes.
pub fn process_macros(input: &str, get: &dyn Fn(&str) -> Option<String>) -> (String, bool) {
    let inp = input.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    let mut state = 0;
    let mut prev = 0u8;
    let mut name_start = 0;
    let mut full = false;
    fn push(out: &mut Vec<u8>, c: u8, full: &mut bool) {
        if out.len() < CBSIZE {
            out.push(c);
        } else {
            *full = true;
        }
    }
    while i < inp.len() && out.len() < CBSIZE {
        let mut c = inp[i];
        i += 1;
        if state != 3 && c == b'\\' && prev != b'\\' {
            if i >= inp.len() {
                break;
            }
            prev = c;
            c = inp[i];
            i += 1;
        }
        match state {
            0 => {
                if c == b'\'' && prev != b'\\' {
                    state = 3;
                } else if c == b'$' && prev != b'\\' {
                    state = 1;
                } else {
                    push(&mut out, c, &mut full);
                }
            }
            1 => {
                if c == b'(' || c == b'{' {
                    state = 2;
                    name_start = i;
                } else {
                    state = 0;
                    push(&mut out, b'$', &mut full);
                    push(&mut out, c, &mut full);
                }
            }
            2 => {
                if c == b')' || c == b'}' {
                    let name = String::from_utf8_lossy(&inp[name_start..i - 1]).into_owned();
                    if let Some(v) = get(&name) {
                        for &b in v.as_bytes() {
                            if out.len() >= CBSIZE {
                                full = true;
                                break;
                            }
                            out.push(b);
                        }
                    }
                    state = 0;
                }
            }
            _ => {
                if c == b'\'' && prev != b'\\' {
                    state = 0;
                } else {
                    push(&mut out, c, &mut full);
                }
            }
        }
        prev = c;
    }
    // The C code NUL-terminates in place, cutting the last byte when the buffer is full.
    let cut = out.len() >= CBSIZE || full;
    if out.len() >= CBSIZE {
        out.truncate(CBSIZE - 1);
    }
    (String::from_utf8_lossy(&out).into_owned(), cut)
}

/// `cli_simple_parse_line`: words separated by spaces and tabs.
pub fn parse_line(s: &str) -> Vec<&str> {
    s.split([' ', '\t']).filter(|w| !w.is_empty()).collect()
}

/// `hexport_r` in text format for the named variables: `name=value\n` sorted by name, then a
/// NUL; `\` and newline in values escaped. With `size` 0 the result is exactly as long as
/// needed; otherwise `size` bytes (zero-filled), or an error when too small.
pub fn export_text(env: &Env, vars: &[&str], size: usize) -> Result<Vec<u8>, String> {
    let mut names: Vec<&String> = env.keys().filter(|k| vars.contains(&k.as_str())).collect();
    names.sort();
    let mut body = Vec::new();
    for k in names {
        body.extend_from_slice(k.as_bytes());
        body.push(b'=');
        for &c in env[k].as_bytes() {
            if c == b'\n' || c == b'\\' {
                body.push(b'\\');
            }
            body.push(c);
        }
        body.push(b'\n');
    }
    // hexport_r's own count is two bytes more per variable than it writes.
    let need = body.len() + 2 * env.keys().filter(|k| vars.contains(&k.as_str())).count() + 1;
    let size = if size == 0 { need } else { size };
    if size < need {
        return Err(format!(
            "Env export buffer too small: {size}, but need {need}"
        ));
    }
    body.resize(size, 0);
    Ok(body)
}

/// `himport_r` in text format without `-d`: applies `data` (up to its first NUL) to `env`.
/// Lines starting with `#` are comments; `name` or `name=` deletes. An empty name stops the
/// import with an error (U-Boot returns failure; what came before stays).
pub fn import_text(env: &mut Env, data: &[u8]) -> Result<(), String> {
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let d = &data[..end];
    let mut i = 0;
    while i < d.len() {
        while i < d.len() && (d[i] == b' ' || d[i] == b'\t') {
            i += 1;
        }
        if i < d.len() && d[i] == b'#' {
            while i < d.len() && d[i] != b'\n' {
                i += 1;
            }
            i += 1;
            continue;
        }
        let name_start = i;
        while i < d.len() && d[i] != b'=' && d[i] != b'\n' {
            i += 1;
        }
        let name = String::from_utf8_lossy(&d[name_start..i]).into_owned();
        let at = |j: usize| d.get(j).copied().unwrap_or(0);
        if at(i) == 0 || at(i + 1) == 0 || at(i) == b'\n' || at(i + 1) == b'\n' {
            // "name", "name=": delete
            i += if at(i) == b'=' { 2 } else { 1 };
            env.remove(&name);
            continue;
        }
        i += 1;
        let mut value = Vec::new();
        while i < d.len() && d[i] != b'\n' {
            if d[i] == b'\\' && i + 1 < d.len() {
                i += 1;
            }
            value.push(d[i]);
            i += 1;
        }
        i += 1;
        if name.is_empty() {
            return Err("env import: empty name".into());
        }
        env.insert(name, String::from_utf8_lossy(&value).into_owned());
    }
    Ok(())
}

/// Linux `memparse`: a number (`0x` hex, `0` octal or decimal) with an optional K, M or G
/// suffix (either case). Returns the value and the rest of the string.
pub fn memparse(s: &str) -> Option<(u64, &str)> {
    let (digits, radix, skip) = if let Some(h) = s.strip_prefix("0x").or(s.strip_prefix("0X")) {
        (h, 16, 2)
    } else if s.len() > 1 && s.starts_with('0') {
        (&s[1..], 8, 1)
    } else {
        (s, 10, 0)
    };
    let n = digits
        .bytes()
        .take_while(|b| (*b as char).is_digit(radix))
        .count();
    if n == 0 && radix != 8 {
        return None;
    }
    let v = if n == 0 {
        0
    } else {
        u64::from_str_radix(&digits[..n], radix).ok()?
    };
    let rest = &s[skip + n..];
    let (shift, rest) = match rest.as_bytes().first() {
        Some(b'k' | b'K') => (10, &rest[1..]),
        Some(b'm' | b'M') => (20, &rest[1..]),
        Some(b'g' | b'G') => (30, &rest[1..]),
        _ => (0, rest),
    };
    Some((v << shift, rest))
}

/// A size or address for the kernel command line in the shortest form `memparse` reads
/// back exactly: `528M`, `4852k`, else `0x…`.
pub fn mem_arg(n: u64) -> String {
    if n != 0 && n.is_multiple_of(1 << 20) {
        format!("{}M", n >> 20)
    } else if n != 0 && n.is_multiple_of(1024) {
        format!("{}k", n >> 10)
    } else {
        format!("{n:#x}")
    }
}

/// Length problems of a command string run with `env`, following `run`: the string itself
/// (U-Boot refuses [`CBSIZE`] or more), every expanded token (cut at 511), each against
/// [`TOKEN_MAX`]. Commands other than `run` are not executed.
pub fn length_problems(cmd: &str, env: &Env) -> Vec<String> {
    let mut out = Vec::new();
    length_walk(cmd, env, &mut out, 0, "command");
    out
}

fn length_walk(cmd: &str, env: &Env, out: &mut Vec<String>, depth: u32, what: &str) {
    if depth > 16 {
        out.push(format!("{what}: run nested too deep"));
        return;
    }
    if cmd.len() > TOKEN_MAX {
        out.push(format!(
            "{what} is {} bytes (U-Boot refuses {CBSIZE} or more; ours stay within {TOKEN_MAX})",
            cmd.len()
        ));
    }
    for t in tokens(cmd) {
        let (x, cut) = process_macros(&t, &|k| env.get(k).cloned());
        if cut || x.len() > TOKEN_MAX {
            out.push(format!(
                "{what}: token `{}` expands to {}{} bytes (U-Boot cuts at {}; ours stay within {TOKEN_MAX})",
                t.trim(),
                if cut { "at least " } else { "" },
                x.len(),
                CBSIZE - 1
            ));
        }
        let argv = parse_line(&x);
        if argv.first() == Some(&"run") {
            for name in &argv[1..] {
                if let Some(body) = env.get(*name) {
                    length_walk(body, env, out, depth + 1, name);
                }
            }
        }
    }
}
