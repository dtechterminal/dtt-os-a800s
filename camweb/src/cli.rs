//! Command-line flags, parsed with the rules of Go's `flag` package so the
//! autorun script and existing invocations keep working: `-name value`,
//! `-name=value`, `--name`, booleans as `-mock` or `-rtsp-control=false`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub listen: String,
    pub sd: String,
    pub rtsp: String,
    pub rtsp_control: bool,
    pub max_viewers: i64,
    pub mock: bool,
    pub mock_dir: String,
    /// Mock mode with only the Phase 1 features.
    pub mock_phase1: bool,
    pub log: String,
    /// Persistent data directory ("" = /data, or a temp dir in mock mode).
    pub data: String,
    pub hotspot_ip: String,
    /// Hotspot SSID for the pairing QR code ("" = from the stock configuration).
    pub hotspot_ssid: String,
    /// Hotspot BSSID ("" = the wlan0 MAC address).
    pub hotspot_bssid: String,
    /// `wpa2-psk`, `wpa3-sae-transition` or `wpa3-sae` ("" = wpa2-psk).
    pub hotspot_security: String,
    /// File holding the hotspot passphrase ("" = from the stock configuration).
    pub hotspot_passphrase_file: String,
    /// Control socket for the display service ("" = /tmp/camweb.ctl, or a temp path in mock).
    pub ctl_socket: String,
    /// Display state file ("" = /tmp/camweb-display.json, or a temp path in mock).
    pub display_file: String,
    /// Client mode: send this command to the control socket and exit.
    pub ctl: String,
    /// Built-in voice pack ("" = /customer/.dtt/voice/en.dttvoice, none in mock mode).
    pub voice_builtin: String,
    /// Comma-separated `hello.features` for the real camera ("" = the Phase 1 set). Only the
    /// Phase 1 features and `voice` are allowed; see [`crate::features_from_flag`].
    pub features: String,
    /// netd's socket for the hotspot details ("" = /run/netd/netd.sock on the camera, "none"
    /// = do not ask netd). Not used with -mock.
    pub netd_socket: String,
    /// perfd's socket ("" = off on the camera, a simulated perfd with -mock; a path turns on
    /// the `performance` and `telemetry` features).
    pub perfd_socket: String,
    /// recorderd's socket for live view ("" = cardv's RTSP stream). With recorderd recording
    /// (Phase 2), camweb relays recorderd's live frames.
    pub recorderd_live: String,
    /// recorderd's socket when recorderd is the recorder ("" = cardv): settings, actions,
    /// moments, stills, deletes, the time zone and live view go to recorderd (v1/recorder.rs).
    pub recorderd: String,
    /// perfd runs on demand (services.toml): ask the supervisor (`supervisor_socket`) to
    /// `start:perfd` when Performance is wanted and perfd's socket does not answer. Serves
    /// Performance mode only: telemetry sidecars need a perfd that runs while recording.
    pub perfd_on_demand: bool,
    /// The supervisor's control socket ("" = /run/dtt/supervisor.sock).
    pub supervisor_socket: String,
    /// The speed-camera directory ("" = /data/speedcams, <data>/speedcams with -mock).
    pub speedcams_dir: String,
    /// dtt-updater's socket ("" = no updater: the `update` feature is off on the camera,
    /// simulated with -mock; a path turns it on, API.md §11).
    pub updater_socket: String,
    /// The updater runs on demand (services.toml): ask the supervisor (`supervisor_socket`)
    /// to `start:updater` when its socket does not answer.
    pub updater_on_demand: bool,
    /// Staging on /data for update packages when the SD card is missing or full ("" =
    /// /data/update, "none" = the card only). Used with -updater-socket.
    pub update_data_dir: String,
    /// The shell's socket for the camera screen's settings ("" = /run/dtt/shell.sock on the
    /// camera, in memory with -mock; "none" = not offered).
    pub shell_socket: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: ":8080".into(),
            sd: "/mnt/mmc".into(),
            rtsp: "127.0.0.1:554".into(),
            rtsp_control: true,
            max_viewers: 2,
            mock: false,
            mock_dir: String::new(),
            mock_phase1: false,
            log: String::new(),
            data: String::new(),
            hotspot_ip: "192.168.1.1".into(),
            hotspot_ssid: String::new(),
            hotspot_bssid: String::new(),
            hotspot_security: String::new(),
            hotspot_passphrase_file: String::new(),
            ctl_socket: String::new(),
            display_file: String::new(),
            ctl: String::new(),
            voice_builtin: String::new(),
            features: String::new(),
            netd_socket: String::new(),
            perfd_socket: String::new(),
            recorderd_live: String::new(),
            recorderd: String::new(),
            perfd_on_demand: false,
            supervisor_socket: String::new(),
            speedcams_dir: String::new(),
            updater_socket: String::new(),
            updater_on_demand: false,
            update_data_dir: String::new(),
            shell_socket: String::new(),
        }
    }
}

/// (name, type, usage, default shown in usage).
const FLAGS: [(&str, &str, &str, &str); 31] = [
    (
        "ctl",
        "string",
        "send a command to a running camweb's control socket and exit (pair-open, pair-approve, pair-deny, pair-close, login-open, login-close, status, clients, revoke <kid>, forget-all, wifi-details, watermark [on|off])",
        "",
    ),
    (
        "ctl-socket",
        "string",
        "control socket for the display service (default /tmp/camweb.ctl)",
        "",
    ),
    (
        "data",
        "string",
        "persistent data directory: keys, clients, history (default /data; a temp dir with -mock)",
        "",
    ),
    (
        "display-file",
        "string",
        "file with the pairing and sign-in codes for the display (default /tmp/camweb-display.json)",
        "",
    ),
    (
        "features",
        "string",
        "comma-separated features to offer on the camera, from events, live, files, gps, settings, actions, time, clients and voice (default: all but voice; not with -mock)",
        "",
    ),
    (
        "hotspot-bssid",
        "string",
        "hotspot BSSID for the pairing QR code (default: the wlan0 MAC address)",
        "",
    ),
    (
        "hotspot-ip",
        "string",
        "address of the hotspot interface",
        "\"192.168.1.1\"",
    ),
    (
        "hotspot-passphrase-file",
        "string",
        "file holding the hotspot passphrase (default: the stock configuration)",
        "",
    ),
    (
        "hotspot-security",
        "string",
        "hotspot security: wpa2-psk, wpa3-sae-transition or wpa3-sae (default wpa2-psk)",
        "",
    ),
    (
        "hotspot-ssid",
        "string",
        "hotspot SSID for the pairing QR code (default: the stock configuration)",
        "",
    ),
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
        "mock-phase1",
        "",
        "with -mock, offer only the Phase 1 (stock recorder) features",
        "",
    ),
    (
        "netd-socket",
        "string",
        "netd's socket, asked for the hotspot SSID, BSSID, passphrase and security (default /run/netd/netd.sock; \"none\" to use the flags and the stock configuration only)",
        "",
    ),
    (
        "perfd-on-demand",
        "",
        "perfd runs on demand: ask the supervisor to start it when Performance is wanted (start:perfd); Performance mode only, no clip telemetry",
        "",
    ),
    (
        "perfd-socket",
        "string",
        "perfd's socket: serves Performance mode and clip telemetry (default: off on the camera, a simulated perfd with -mock; \"none\" turns it off)",
        "",
    ),
    (
        "recorderd",
        "string",
        "recorderd's socket when recorderd is the recorder: settings, actions, moments, stills, deletes, the time zone and live view go to it (default: off, cardv)",
        "",
    ),
    (
        "recorderd-live",
        "string",
        "recorderd's socket: live view relays recorderd's frames instead of the camera's RTSP stream (default: off, RTSP)",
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
    (
        "shell-socket",
        "string",
        "the shell's socket for the camera screen settings driving_view, driving_keys and language (default /run/dtt/shell.sock; in memory with -mock; none = not offered)",
        "",
    ),
    (
        "speedcams-dir",
        "string",
        "the speed-camera list, its voice pack and settings, read by speedcamd (default /data/speedcams; <data>/speedcams with -mock)",
        "",
    ),
    (
        "supervisor-socket",
        "string",
        "dtt-supervisor's control socket, for -perfd-on-demand and -updater-on-demand (default /run/dtt/supervisor.sock)",
        "",
    ),
    (
        "update-data-dir",
        "string",
        "staging on /data for update packages when the SD card is missing or full, with -updater-socket (default /data/update; none = the card only)",
        "",
    ),
    (
        "updater-on-demand",
        "",
        "the updater runs on demand: ask the supervisor to start it when its socket does not answer (start:updater)",
        "",
    ),
    (
        "updater-socket",
        "string",
        "dtt-updater's socket: verifies and installs uploaded packages (the update feature; default: off on the camera, simulated with -mock)",
        "",
    ),
    (
        "voice-builtin",
        "string",
        "the firmware's built-in voice pack (default /customer/.dtt/voice/en.dttvoice, in the vendor image; none with -mock)",
        "",
    ),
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
            "data" => c.data = value.clone(),
            "hotspot-ip" => c.hotspot_ip = value.clone(),
            "hotspot-ssid" => c.hotspot_ssid = value.clone(),
            "hotspot-bssid" => c.hotspot_bssid = value.clone(),
            "hotspot-security" => c.hotspot_security = value.clone(),
            "hotspot-passphrase-file" => c.hotspot_passphrase_file = value.clone(),
            "ctl-socket" => c.ctl_socket = value.clone(),
            "display-file" => c.display_file = value.clone(),
            "ctl" => c.ctl = value.clone(),
            "voice-builtin" => c.voice_builtin = value.clone(),
            "features" => c.features = value.clone(),
            "netd-socket" => c.netd_socket = value.clone(),
            "perfd-socket" => c.perfd_socket = value.clone(),
            "recorderd-live" => c.recorderd_live = value.clone(),
            "recorderd" => c.recorderd = value.clone(),
            "perfd-on-demand" => {
                c.perfd_on_demand = parse_bool(&value).ok_or_else(|| invalid("parse error"))?
            }
            "supervisor-socket" => c.supervisor_socket = value.clone(),
            "speedcams-dir" => c.speedcams_dir = value.clone(),
            "updater-socket" => c.updater_socket = value.clone(),
            "updater-on-demand" => {
                c.updater_on_demand = parse_bool(&value).ok_or_else(|| invalid("parse error"))?
            }
            "update-data-dir" => c.update_data_dir = value.clone(),
            "shell-socket" => c.shell_socket = value.clone(),
            "mock-phase1" => {
                c.mock_phase1 = parse_bool(&value).ok_or_else(|| invalid("parse error"))?
            }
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
