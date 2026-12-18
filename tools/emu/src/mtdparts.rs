//! `mtdparts=` strings, as U-Boot's `mtdparts` variable and the kernel's
//! command line use them: `nand0:768k@1280k(IPL0),384k(IPL_CUST0),...,-(UBI)`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

fn size(s: &str) -> Result<u64, String> {
    let (num, mult) = match s.chars().last() {
        Some('k' | 'K') => (&s[..s.len() - 1], 1024),
        Some('m' | 'M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g' | 'G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    let n = match num.strip_prefix("0x").or_else(|| num.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16),
        None => num.parse(),
    }
    .map_err(|_| format!("bad size {s:?}"))?;
    Ok(n * mult)
}

/// Parses one device's definition (an optional `mtdparts=` prefix is allowed).
/// Returns the mtd-id and the partitions; `-` takes the rest of `total`.
pub fn parse(s: &str, total: u64) -> Result<(String, Vec<Part>), String> {
    let s = s.trim();
    let s = s.strip_prefix("mtdparts=").unwrap_or(s);
    let (id, list) = s.split_once(':').ok_or("mtdparts: no ':'")?;
    let mut parts = Vec::new();
    let mut next = 0u64;
    for def in list.split(',') {
        let (spec, rest) = def
            .split_once('(')
            .ok_or_else(|| format!("mtdparts: no name in {def:?}"))?;
        let (name, _flags) = rest
            .split_once(')')
            .ok_or_else(|| format!("mtdparts: unclosed name in {def:?}"))?;
        let (sz, off) = match spec.split_once('@') {
            Some((a, b)) => (a, Some(size(b)?)),
            None => (spec, None),
        };
        let offset = off.unwrap_or(next);
        let size = if sz == "-" {
            total
                .checked_sub(offset)
                .ok_or("mtdparts: offset past the end")?
        } else {
            size(sz)?
        };
        if offset + size > total {
            return Err(format!("mtdparts: {name} ends past the flash"));
        }
        parts.push(Part {
            name: name.to_string(),
            offset,
            size,
        });
        next = offset + size;
    }
    Ok((id.to_string(), parts))
}

/// The `mtdparts=` value in a kernel command line or `bootargs`.
pub fn from_cmdline(cmdline: &str) -> Option<&str> {
    cmdline
        .split_whitespace()
        .find_map(|t| t.strip_prefix("mtdparts="))
}
