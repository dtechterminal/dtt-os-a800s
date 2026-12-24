//! Host simulator: runs a script against the real controller and writes PNG frames.
//!
//! ```text
//! shell-sim SCRIPT OUTDIR [--format argb4444|argb8888|argb1555] [--settings JSON]
//! shell-sim --uboot-logo OUT.jpg
//! shell-sim --misc-pictures DIR
//! shell-sim --watermarks DIR
//! shell-sim --language-packs DIR
//! shell-sim --dots-gallery DIR
//! ```
//!
//! `--uboot-logo` writes the power-on logo U-Boot shows from MISC (`os/board/a800s/misc/`);
//! `--misc-pictures` writes it and the update pictures under their MISC file names;
//! `--watermarks` writes the clip watermark bitmaps (`DIR/dtt`, `DIR/off`);
//! `--language-packs` writes the packs the app carries (`shell/packs/`, README "Languages");
//! `--dots-gallery` writes the 19 Two dots boards with their own sample values, as RGBA overlays,
//! for comparing with the design.

use std::path::PathBuf;
use std::process::ExitCode;

use shell::gfx::PixelFormat;
use shell::model::Settings;
use shell::sim::{Sim, parse_script};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 2 && args[0] == "--uboot-logo" {
        return match shell::png_out::uboot_logo(std::path::Path::new(&args[1])) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{}: {e}", args[1]);
                ExitCode::FAILURE
            }
        };
    }
    if args.len() == 2 && args[0] == "--dots-gallery" {
        return match shell::gallery::write_all(std::path::Path::new(&args[1])) {
            Ok(files) => {
                for f in files {
                    println!("{}", f.display());
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}: {e}", args[1]);
                ExitCode::FAILURE
            }
        };
    }
    if args.len() == 2 && args[0] == "--misc-pictures" {
        return match shell::png_out::misc_pictures(std::path::Path::new(&args[1])) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{}: {e}", args[1]);
                ExitCode::FAILURE
            }
        };
    }
    if args.len() == 2 && args[0] == "--watermarks" {
        return match shell::watermark::write_all(std::path::Path::new(&args[1])) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{}: {e}", args[1]);
                ExitCode::FAILURE
            }
        };
    }
    if args.len() == 2 && args[0] == "--language-packs" {
        let dir = std::path::Path::new(&args[1]);
        std::fs::create_dir_all(dir).expect("directory");
        for (l, pack) in shell::i18n::Lang::ALL[1..].iter().zip(shell::assets::PACKS) {
            let p = dir.join(format!("{}.dttlang", l.code()));
            std::fs::write(&p, pack).expect("pack");
            println!("{} {}", p.display(), pack.len());
        }
        return ExitCode::SUCCESS;
    }
    if args.len() < 2 {
        eprintln!(
            "usage: shell-sim SCRIPT OUTDIR [--format F] [--settings JSON] [--maps DIR|town]"
        );
        return ExitCode::from(2);
    }
    let mut format = PixelFormat::Argb4444;
    let mut settings = Settings::default();
    let mut maps: Option<String> = None;
    let mut i = 2;
    while i + 1 < args.len() {
        match args[i].as_str() {
            "--format" => {
                format = serde_json::from_value(serde_json::json!(args[i + 1])).expect("format")
            }
            "--settings" => settings = serde_json::from_str(&args[i + 1]).expect("settings JSON"),
            "--maps" => maps = Some(args[i + 1].clone()),
            _ => {}
        }
        i += 2;
    }
    let text = match std::fs::read_to_string(&args[0]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}: {e}", args[0]);
            return ExitCode::FAILURE;
        }
    };
    let steps = match parse_script(&text) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let out = PathBuf::from(&args[1]);
    std::fs::create_dir_all(&out).expect("output directory");
    let mut sim = Sim::new(format, settings);
    // Map packs for the navigation screens: a folder of `*.dttmap`, or `town` for the made-up
    // town the tests use (dtt_nav::fixture).
    if let Some(m) = maps {
        use shell::mapview::{DirOpener, Engine, MemOpener, Opener, RouteAt, Routed};
        let opener: Box<dyn Opener> = if m == "town" {
            // With a route across the town, drawn when the script's `nav` section names it.
            let pack = dtt_nav::fixture::town_pack();
            Box::new(Routed(
                MemOpener(pack.clone()),
                RouteAt::Bytes(shell::mapview::town_route(pack)),
            ))
        } else {
            let route = PathBuf::from(&m).join("route.bin");
            Box::new(Routed(DirOpener(m.into()), RouteAt::File(route)))
        };
        sim.shell.set_map_engine(Engine::inline(opener));
    }
    let mut failed = false;
    sim.run(&steps, |s, name| {
        let p = out.join(format!("{name}.png"));
        let video = s.fakes.borrow().video;
        match shell::png_out::write(&s.panel.borrow(), video, &p) {
            Ok(()) => println!("{}", p.display()),
            Err(e) => {
                eprintln!("{}: {e}", p.display());
                failed = true;
            }
        }
    });
    let st = sim.shell.stats();
    println!(
        "frames {} (full {}), skipped {}, pixels {}, simulated {} ms",
        st.frames, st.full_frames, st.skipped, st.pixels, sim.t
    );
    std::fs::write(out.join("trace.txt"), sim.shell.log.join("\n") + "\n").expect("trace");
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
