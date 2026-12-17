//! Command-line flags, parsed with the rules of Go's `flag` package so the
//! autorun script and existing invocations keep working: `-name value`,
//! `-name=value`, `--name`, booleans as `-mock` or `-rtsp-control=false`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub listen: String,
    pub sd: String,
    pub rtsp: String,
    pub password: String,
    pub rtsp_control: bool,
    pub max_viewers: i64,
    pub mock: bool,
    pub mock_dir: String,
    pub log: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: ":8080".into(),
            sd: "/mnt/mmc".into(),
            rtsp: "127.0.0.1:554".into(),
            password: String::new(),
            rtsp_control: true,
            max_viewers: 2,
            mock: false,
            mock_dir: String::new(),
            log: String::new(),
        }
    }
}

/// (name, type, usage, default shown in usage).
const FLAGS: [(&str, &str, &str, &str); 9] = [
    ("listen", "string", "HTTP listen address", "\":8080\""),
    ("log", "string", "log to this file instead of stderr", ""),
    ("max-viewers", "int", "maximum concurrent live viewers", "2"),
    (
        "mock",
        "",
        "run against a simulated camera (for development)",
        "",
    ),
    (
        "mock-dir",
        "string",
        "SD card directory for -mock (default: a cached temp dir)",
        "",
    ),
    (
        "password",
        "string",
        "require this password (HTTP basic auth); defaults to camweb_password in config.txt",
        "",
    ),
    (
        "rtsp",
        "string",
        "camera RTSP server host:port",
        "\"127.0.0.1:554\"",
    ),
    (
        "rtsp-control",
        "",
        "turn the camera's RTSP streamer on/off around live viewing",
        "true",
    ),
    ("sd", "string", "SD card mount point", "\"/mnt/mmc\""),
];

/// Usage text in Go's format.
pub fn usage(prog: &str) -> String {
    let mut s = format!("Usage of {prog}:\n");
    for (name, typ, help, def) in FLAGS {
        s.push_str(&format!("  -{name}"));
        if !typ.is_empty() {
            s.push_str(&format!(" {typ}"));
        }
        s.push_str(&format!("\n    \t{help}"));
        if !def.is_empty() {
            s.push_str(&format!(" (default {def})"));
        }
        s.push('\n');
    }
    s
}

pub enum CliError {
    /// -h / -help: print usage, exit 0.
    Help,
    /// Bad flag: print the message and usage, exit 2.
    Bad(String),
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn parse_int(s: &str) -> Option<i64> {
    let (neg, d) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let d = d.replace('_', "");
    let v = if let Some(h) = d.strip_prefix("0x").or_else(|| d.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()?
    } else if let Some(b) = d.strip_prefix("0b").or_else(|| d.strip_prefix("0B")) {
        i64::from_str_radix(b, 2).ok()?
    } else if let Some(o) = d.strip_prefix("0o").or_else(|| d.strip_prefix("0O")) {
        i64::from_str_radix(o, 8).ok()?
    } else if d.len() > 1 && d.starts_with('0') {
        i64::from_str_radix(&d[1..], 8).ok()?
    } else {
        if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        d.parse().ok()?
    };
    Some(if neg { -v } else { v })
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Config, CliError> {
    let mut c = Config::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.len() < 2 || !a.starts_with('-') {
            break; // first non-flag argument ends the flags
        }
        let body = if let Some(b) = a.strip_prefix("--") {
            if b.is_empty() {
                break; // "--" terminates the flags
            }
            b
        } else {
            &a[1..]
        };
        if body.starts_with('-') || body.starts_with('=') {
            return Err(CliError::Bad(format!("bad flag syntax: {a}")));
        }
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (body, None),
        };
        i += 1;
        if name == "h" || name == "help" {
            return Err(CliError::Help);
        }
        let Some(&(_, typ, _, _)) = FLAGS.iter().find(|f| f.0 == name) else {
            return Err(CliError::Bad(format!(
                "flag provided but not defined: -{name}"
            )));
        };
        let value = if typ.is_empty() {
            inline.unwrap_or_else(|| "true".into())
        } else if let Some(v) = inline {
            v
        } else if i < args.len() {
            i += 1;
            args[i - 1].clone()
        } else {
            return Err(CliError::Bad(format!("flag needs an argument: -{name}")));
        };
        let invalid =
            |why: &str| CliError::Bad(format!("invalid value {value:?} for flag -{name}: {why}"));
        match name {
            "listen" => c.listen = value.clone(),
            "sd" => c.sd = value.clone(),
            "rtsp" => c.rtsp = value.clone(),
            "password" => c.password = value.clone(),
            "mock-dir" => c.mock_dir = value.clone(),
            "log" => c.log = value.clone(),
            "rtsp-control" => {
                c.rtsp_control = parse_bool(&value).ok_or_else(|| invalid("parse error"))?
            }
            "mock" => c.mock = parse_bool(&value).ok_or_else(|| invalid("parse error"))?,
            "max-viewers" => {
                c.max_viewers = parse_int(&value).ok_or_else(|| invalid("parse error"))?
            }
            _ => unreachable!("flag table and match agree"),
        }
    }
    Ok(c)
}
