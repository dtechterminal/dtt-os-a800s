//! `dtt`: the camera image's multi-call binary. Every DTT OS daemon that runs from the slot
//! is one applet here, so the slot carries one copy of std, musl, serde and the rest instead
//! of seven: 3,936,890 bytes gzipped as seven binaries, 2,097,930 as `dtt` (README).
//!
//! The image installs `/usr/bin/dtt` and links each applet's old path to it
//! (`os/package/dtt-bins`), so `services.toml`, the scripts and `pidof camweb` work as before.
//! The applet is chosen by the name it was started under (`argv[0]`, as the supervisor and the
//! links give it), or by the first argument (`dtt camweb -data …`), which re-executes the
//! binary under the applet's name so the applet sees its usual arguments.
//!
//! Each applet runs its own crate's `main`, compiled here from that crate's main file: nothing
//! is duplicated, and host builds and tests keep the separate binaries. Not here: recorderd's
//! camera build, which is a dynamic glibc binary because the MI libraries it opens are glibc
//! (recorderd/README.md); a static binary cannot `dlopen` them.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode, Termination};

#[path = "../../camweb/src/main.rs"]
mod camweb_main;
#[path = "../../supervisor/src/bin/cardv-wrapper.rs"]
mod cardv_wrapper_main;
#[path = "../../supervisor/src/bin/dtt-supervisor.rs"]
mod dtt_supervisor_main;
#[path = "../../updater/src/bin/dtt-updater.rs"]
mod dtt_updater_main;
#[path = "../../netd/src/main.rs"]
mod netd_main;
#[path = "../../perf/src/bin/perfd.rs"]
mod perfd_main;
#[path = "../../shell/src/main.rs"]
mod shell_main;
#[path = "../../speedcam/src/bin/speedcamd.rs"]
mod speedcamd_main;

/// Applet names: the file names of the separate binaries, and of the links in the image.
pub const APPLETS: [&str; 8] = [
    "camweb",
    "cardv-wrapper",
    "dtt-supervisor",
    "dtt-updater",
    "netd",
    "perfd",
    "shell",
    "speedcamd",
];

/// Runs `f`, an applet's `main` (which returns `()` or a [`Termination`]), to an exit code.
fn report<T: Termination>(f: fn() -> T) -> ExitCode {
    f().report()
}

fn run(applet: &str) -> Option<ExitCode> {
    Some(match applet {
        "camweb" => report(camweb_main::main),
        "cardv-wrapper" => report(cardv_wrapper_main::main),
        "dtt-supervisor" => report(dtt_supervisor_main::main),
        "dtt-updater" => report(dtt_updater_main::main),
        "netd" => report(netd_main::main),
        "perfd" => report(perfd_main::main),
        "shell" => report(shell_main::main),
        "speedcamd" => report(speedcamd_main::main),
        _ => return None,
    })
}

/// The file name of `argv[0]`.
fn applet_name(arg0: &OsString) -> String {
    Path::new(arg0)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: dtt APPLET [ARGS...], or run through a link named after the applet\napplets: {}",
        APPLETS.join(" ")
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_default();
    if let Some(code) = run(&applet_name(&arg0)) {
        return code;
    }
    let Some(first) = args.next() else {
        return usage();
    };
    let applet = first.to_string_lossy().into_owned();
    if applet == "--list" {
        println!("{}", APPLETS.join("\n"));
        return ExitCode::SUCCESS;
    }
    if !APPLETS.contains(&applet.as_str()) {
        return usage();
    }
    // Start again under the applet's name, so it parses its arguments as it always has.
    let exe = if Path::new("/proc/self/exe").exists() {
        "/proc/self/exe".into()
    } else {
        match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("dtt: {e}");
                return ExitCode::FAILURE;
            }
        }
    };
    let e = Command::new(exe).arg0(&applet).args(args).exec();
    eprintln!("dtt {applet}: {e}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

    #[test]
    fn every_applet_dispatches_and_nothing_else_does() {
        assert_eq!(applet_name(&"/usr/bin/camweb".into()), "camweb");
        assert_eq!(applet_name(&"/pkg/a/bin/netd".into()), "netd");
        assert!(run("dtt").is_none() && run("recorderd").is_none() && run("").is_none());
        let mut sorted = APPLETS;
        sorted.sort_unstable();
        assert_eq!(sorted, APPLETS, "sorted, no duplicates");
    }

    /// The image links exactly these names to /usr/bin/dtt (os/package/dtt-bins).
    #[test]
    fn the_image_links_every_applet() {
        let mk =
            std::fs::read_to_string(format!("{ROOT}/os/package/dtt-bins/dtt-bins.mk")).unwrap();
        let line = mk
            .lines()
            .find(|l| l.starts_with("DTT_BINS_APPLETS ="))
            .expect("DTT_BINS_APPLETS in dtt-bins.mk");
        let mut names: Vec<&str> = line["DTT_BINS_APPLETS =".len()..]
            .split_whitespace()
            .collect();
        names.sort_unstable();
        assert_eq!(names, APPLETS);
    }

    /// Every program services.toml starts from /usr/bin is an applet (recorderd, a separate
    /// glibc binary, once it is in the image; navd, an add-on the updater installs, never is).
    #[test]
    fn services_start_applets() {
        let toml = std::fs::read_to_string(format!(
            "{ROOT}/os/board/a800s/rootfs_overlay/etc/dtt/services.toml"
        ))
        .unwrap();
        let mut seen = 0;
        for l in toml.lines().filter(|l| !l.trim_start().starts_with('#')) {
            for part in l.split('"').skip(1).step_by(2) {
                if let Some(name) = part.strip_prefix("/usr/bin/") {
                    assert!(
                        APPLETS.contains(&name) || ["recorderd", "navd"].contains(&name),
                        "services.toml starts /usr/bin/{name}, which is no applet"
                    );
                    seen += 1;
                }
            }
        }
        assert!(seen >= 5, "{seen} /usr/bin programs in services.toml");
    }
}
