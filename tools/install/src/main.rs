//! `dtt-install`: puts DTT Dashcam on a memory card, for people without a toolchain.
//!
//! ```text
//! dtt-install [--files FOLDER] [70MAI_FILE [CARD_OR_FOLDER]]
//! ```
//!
//! Started without arguments (a double click) it asks for what is missing. It checks the
//! signed DTT Dashcam files beside it ([`bundle`]) and the owner's own 70mai file ([`stock`]),
//! builds `FW_DR2800.bin` with `fwpack::sdcard::build_install` (always the tested set-up,
//! `--boot-env stock --mma-heap 0x10000000`; there is no option for another), writes it to the
//! card and reads it back ([`card`]). No network: nothing is downloaded or sent.

mod bundle;
mod card;
mod stock;
mod volumes;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: dtt-install [--files FOLDER] [70MAI_FILE [CARD_OR_FOLDER]]

  70MAI_FILE       your own copy of 70mai's firmware 2.2.31ww for the A800S
  CARD_OR_FOLDER   the camera's memory card (its top folder), or a folder on this computer
  --files FOLDER   the DTT Dashcam files, if they are not next to this program

Without a file or a card, the program asks for them.";

/// In a test build only; tools/release/package-installers.py refuses a program that has it.
#[cfg(feature = "test-stock")]
const TEST_MARK: &str = "DTT-INSTALL-TEST-BUILD-NOT-FOR-RELEASE";

#[derive(Default, Debug, PartialEq, Eq)]
struct Args {
    files: Option<PathBuf>,
    stock: Option<PathBuf>,
    card: Option<PathBuf>,
}

fn parse_args(args: &[std::ffi::OsString]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        if x == "--files" {
            a.files = Some(it.next().ok_or("--files needs a folder")?.into());
        } else if x.to_string_lossy().starts_with("--") {
            return Err(format!("unknown option {}", x.to_string_lossy()));
        } else if a.stock.is_none() {
            a.stock = Some(x.into());
        } else if a.card.is_none() {
            a.card = Some(x.into());
        } else {
            return Err("too many arguments".into());
        }
    }
    Ok(a)
}

/// One line from the person; an ended input stops the program.
fn ask(question: &str) -> Result<String, String> {
    print!("{question} ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    match std::io::stdin().read_line(&mut s) {
        Ok(n) if n > 0 => Ok(s.trim().to_string()),
        _ => Err("Stopped: no answer. Nothing was written.".into()),
    }
}

fn yes(answer: &str) -> bool {
    matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes")
}

/// A path as terminals write a dragged file: in quotes, or with `\` before special characters.
fn dragged(s: &str) -> PathBuf {
    let s = s.trim();
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner.into();
        }
    }
    if cfg!(windows) || Path::new(s).exists() {
        return s.into();
    }
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' {
            chars.next().unwrap_or('\\')
        } else {
            c
        });
    }
    out.into()
}

/// Where a 70mai file is likely to be.
fn usual_places() -> Vec<PathBuf> {
    let mut d = Vec::new();
    if let Some(p) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(Path::parent)
    {
        d.push(p.to_path_buf());
    }
    d.extend(std::env::current_dir());
    if let Some(h) = std::env::home_dir() {
        d.push(h.join("Downloads"));
    }
    d
}

fn ask_stock() -> Result<stock::Stock, String> {
    if let Some(s) = stock::find(&usual_places()) {
        println!("  Found {} (70mai {}).", s.path.display(), s.info.version);
        let a = ask("  Use this file? [Y/n]")?;
        if a.is_empty() || yes(&a) {
            return Ok(s);
        }
    }
    println!(
        "  It is your own copy of 70mai's firmware 2.2.31ww. It is only read, never sent anywhere."
    );
    loop {
        let a = ask("  Drag the file into this window and press Enter:")?;
        if a.is_empty() {
            continue;
        }
        match stock::load(&dragged(&a)) {
            Ok(s) => return Ok(s),
            Err(e) => println!("  {e}"),
        }
    }
}

fn ask_card() -> Result<card::Target, String> {
    loop {
        let all = volumes::list();
        let cards: Vec<_> = all.iter().filter(|v| v.card_like).collect();
        for (i, v) in cards.iter().enumerate() {
            println!("  {}) {}  ({v})", i + 1, v.path.display());
        }
        let a = if cards.is_empty() {
            println!("  No memory card found. Put the camera's card into this computer.");
            ask("  Press Enter to look again, or drag the card (or a folder) here:")?
        } else {
            ask(
                "  Which one is the camera's card? Type its number, or drag the card (or a folder) here:",
            )?
        };
        if a.is_empty() {
            continue;
        }
        let path = match a.parse::<usize>() {
            Ok(n) if (1..=cards.len()).contains(&n) => cards[n - 1].path.clone(),
            _ => dragged(&a),
        };
        match card::inspect(&path, &all) {
            Ok(t) => return Ok(t),
            Err(e) => println!("  {e}\n"),
        }
    }
}

/// Percentages on one line of a terminal; nothing in a log.
fn percent(what: &'static str) -> impl FnMut(u64, u64) {
    let show = std::io::stdout().is_terminal();
    let mut last = u64::MAX;
    move |done, total| {
        let p = done * 100 / total.max(1);
        if show && p != last {
            last = p;
            print!("\r  {what} {p}%  ");
            if p >= 100 {
                println!();
            }
            let _ = std::io::stdout().flush();
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    #[cfg(feature = "test-stock")]
    println!("{TEST_MARK}");
    let files = bundle::load(&bundle::folder(args.files)?, &bundle::keys()?)?;
    println!(
        "DTT Dashcam {} for the 70mai A800S\n\n\
         Unofficial firmware, not made or supported by 70mai; use it at your own risk.\n\
         The DTT Dashcam files next to this program are complete and signed by us.\n",
        files.manifest.version
    );

    println!("Step 1 of 3: the 70mai file");
    let stock = match &args.stock {
        Some(p) => stock::load(p)?,
        None => ask_stock()?,
    };
    println!(
        "  {}: 70mai {}, unchanged.\n",
        stock.path.display(),
        stock.info.version
    );

    println!("Step 2 of 3: the memory card");
    let target = match &args.card {
        Some(p) => card::inspect(p, &volumes::list())?,
        None => ask_card()?,
    };
    let place = target.dir.display();
    if target.replaces {
        println!("  The DTT Dashcam update file already there will be replaced.");
    }
    if args.card.is_none() {
        let a = ask(&format!("  Write DTT Dashcam to {place}? [y/N]"))?;
        if !yes(&a) {
            return Err("Stopped. Nothing was written.".into());
        }
    }
    println!("  Writing to {place}. Other files there are not touched.\n");

    println!("Step 3 of 3: building and writing");
    let built = fwpack::sdcard::build_install(
        &stock.bytes,
        &files.slot,
        &files.misc,
        &fwpack::sdcard::packtime_now(),
        &mut percent("Building"),
    )
    .map_err(|e| format!("The camera file could not be built, so nothing was written: {e}"))?;
    let out = card::write(&target, &built.image, &mut percent("Writing"))?;
    println!(
        "  Written and read back: {} ({:.1} MB, SHA-256 {})\n",
        out.display(),
        built.image.len() as f64 / 1e6,
        fwpack::image::sha256_hex(&built.image)
    );
    let copy = if target.is_card {
        "Eject the card on this computer, then put it into the camera."
    } else {
        "Copy FW_DR2800.bin to the top of the camera's card (not into a folder), eject the\n     card and put it into the camera."
    };
    println!(
        "What to do now:\n\
         \x20 1. {copy}\n\
         \x20 2. Connect the camera to car or USB power. It does not update on its battery.\n\
         \x20    If it asks whether to install the update, press the right key. It takes two to\n\
         \x20    three minutes; don't cut the power until the camera has restarted.\n\
         \x20 3. When the camera records again, delete FW_DR2800.bin from the card.\n\n\
         Keep your 70mai file: with it you can go back to 70mai's own software."
    );
    Ok(())
}

fn main() -> ExitCode {
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    if raw.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse_args(&raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("dtt-install: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let r = run(args);
    if let Err(e) = &r {
        eprintln!("\n{e}");
    }
    // Started by a double click: the window closes with the program.
    if raw.is_empty() && std::io::stdin().is_terminal() {
        let _ = ask("\nPress Enter to close.");
    }
    if r.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let p = |a: &[&str]| parse_args(&a.iter().map(Into::into).collect::<Vec<_>>());
        assert_eq!(p(&[]).unwrap(), Args::default());
        let a = p(&["fw.bin", "--files", "set", "E:\\"]).unwrap();
        assert_eq!(a.files, Some("set".into()));
        assert_eq!(
            (a.stock, a.card),
            (Some("fw.bin".into()), Some("E:\\".into()))
        );
        assert!(p(&["a", "b", "c"]).is_err());
        assert!(
            p(&["--boot-env", "ab"])
                .unwrap_err()
                .contains("unknown option")
        );
    }

    #[test]
    fn dragged_paths() {
        assert_eq!(
            dragged("\"C:\\My Files\\fw.bin\" "),
            Path::new("C:\\My Files\\fw.bin")
        );
        assert_eq!(
            dragged("'/media/me/NO NAME'"),
            Path::new("/media/me/NO NAME")
        );
        if !cfg!(windows) {
            assert_eq!(
                dragged("/Volumes/NO\\ NAME "),
                Path::new("/Volumes/NO NAME")
            );
        }
    }
}
