//! The image size gate (`os/board/a800s/slot-size-gate`, run by `post-image.sh`): the reserve
//! under what U-Boot's `bootcmd` reads of rootfs, and growth over the recorded size of each
//! kind of image. Run in `sh` with the build switches in the environment.

use std::process::{Command, Output};

const BOARD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../os/board/a800s");
/// What the stock `bootcmd` reads of rootfs: the model's `nand read.e … rootfs 0x780000`.
const BOOT_READ: u64 = 0x78_0000;
const KIB: u64 = 1024;

/// The gate on an image of `size` bytes, built with `switches`, against `baselines` (the
/// file's text; `None`: the committed file).
fn gate(size: u64, switches: &[&str], baselines: Option<&str>) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Command::new("sh");
    c.arg(format!("{BOARD}/slot-size-gate"))
        .arg(size.to_string())
        .arg(BOOT_READ.to_string());
    if let Some(b) = baselines {
        let f = dir.path().join("baselines.txt");
        std::fs::write(&f, b).unwrap();
        c.arg(f);
    }
    for v in [
        "DTT_DEBUG_SDLOG",
        "DTT_DEBUG_LAB",
        "DTT_LAB_RECORDER",
        "DTT_LAB_MI_TRACE",
    ] {
        c.env_remove(v);
    }
    for s in switches {
        c.env(s, "1");
    }
    c.output().unwrap()
}

fn text(o: &Output) -> (bool, String, String) {
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

const LAB: [&str; 2] = ["DTT_DEBUG_SDLOG", "DTT_DEBUG_LAB"];

#[test]
fn the_gate_reads_what_the_boot_model_reads() {
    // One limit in three places: fwpack refuses a bigger slot, the U-Boot model reads this
    // much, and post-image.sh hands the same figure to the gate.
    assert_eq!(fwpack::image::SLOT_MAX as u64, BOOT_READ);
    assert!(fwpack::bootenv::STOCK_BOOTCMD.contains("nand read.e 0x21000000 rootfs 0x780000;"));
    let post = std::fs::read_to_string(format!("{BOARD}/post-image.sh")).unwrap();
    assert!(
        post.contains("STOCK_READ=$((0x780000))\n") && post.contains("BOOT_READ=$STOCK_READ\n")
    );
    assert!(post.contains("slot-size-gate\" \"$padded\" \"$BOOT_READ\") || exit 1\n"));
}

#[test]
fn an_image_grown_past_its_baseline_fails_until_the_baseline_says_so() {
    let base = "# comment\nnormal 4000000\nlab 5000192\n";
    // 64 KiB over: still allowed. One page more: the build fails and names the line to record.
    let (ok, out, _) = text(&gate(5_000_192 + 64 * KIB, &LAB, Some(base)));
    assert!(
        ok && out.contains("lab: 64 KiB over its baseline of 5000192 bytes"),
        "{out}"
    );
    let grown = 5_000_192 + 64 * KIB + 2048;
    let (ok, out, err) = text(&gate(grown, &LAB, Some(base)));
    assert!(!ok && out.is_empty());
    assert!(
        err.contains("slot.img (lab) is 5067776 bytes, 66 KiB over its baseline of 5000192"),
        "{err}"
    );
    assert!(err.contains("\"lab 5067776\""), "{err}");
    // The explicit new baseline (the last line for a kind counts) lets the same image through.
    let (ok, out, _) = text(&gate(grown, &LAB, Some(&format!("{base}lab {grown}\n"))));
    assert!(ok && out.contains("lab: 0 KiB over its baseline"), "{out}");
    // Smaller than recorded: passes and says the line can come down.
    let (ok, out, _) = text(&gate(4_900_000, &LAB, Some(base)));
    assert!(
        ok && out.contains("lab: 97 KiB under its baseline"),
        "{out}"
    );
}

#[test]
fn each_kind_of_image_has_its_own_baseline() {
    let base = "normal 4000000\ndebug 4010000\nlab 5000000\n";
    // The lab image passes against its own line, and would fail against the normal one.
    assert!(gate(5_000_000, &LAB, Some(base)).status.success());
    let (ok, _, err) = text(&gate(5_000_000, &[], Some(base)));
    assert!(!ok && err.contains("slot.img (normal)"), "{err}");
    for (switches, kind) in [
        (&[][..], "normal"),
        (&["DTT_DEBUG_SDLOG"][..], "debug"),
        (&LAB[..], "lab"),
        (
            &["DTT_DEBUG_SDLOG", "DTT_DEBUG_LAB", "DTT_LAB_RECORDER"][..],
            "lab-recorder",
        ),
        (
            &["DTT_DEBUG_SDLOG", "DTT_DEBUG_LAB", "DTT_LAB_MI_TRACE"][..],
            "lab-mitrace",
        ),
        // The lab switches mean nothing without the debug image (os/build.sh refuses them).
        (&["DTT_DEBUG_LAB", "DTT_LAB_RECORDER"][..], "normal"),
    ] {
        let (ok, out, _) = text(&gate(3_000_000, switches, Some("")));
        assert!(
            ok && out.contains(&format!("gate         {kind}: no baseline")),
            "{kind}: {out}"
        );
        assert!(out.contains(&format!("\"{kind} 3000000\"")), "{out}");
    }
    let (ok, _, err) = text(&gate(5_000_000, &LAB, Some("lab 5,000,000\n")));
    assert!(!ok && err.contains("is not a number"), "{err}");
}

#[test]
fn the_reserve_under_the_boot_read_fails_whatever_the_baseline_says() {
    // Exactly 64 KiB left passes; a byte less fails, also with a baseline that allows it.
    let edge = BOOT_READ - 64 * KIB;
    let base = format!("normal {edge}\n");
    assert!(gate(edge, &[], Some(&base)).status.success());
    let (ok, _, err) = text(&gate(edge + 1, &[], Some(&base)));
    assert!(
        !ok && err.contains("63 KiB left of the bootcmd read of 7864320 bytes"),
        "{err}"
    );
    // lab6 (CAMERA-ISSUES S9) had 14 KiB left and lab15c was 158 KiB over: both stop here.
    assert!(!gate(7_849_984, &LAB, Some("")).status.success());
    assert!(!gate(8_026_112, &LAB, Some("")).status.success());
}

#[test]
fn the_committed_baselines_are_sizes_an_image_can_have() {
    let file = std::fs::read_to_string(format!("{BOARD}/slot-size-baseline.txt")).unwrap();
    let mut kinds = Vec::new();
    for l in file
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let f: Vec<&str> = l.split_whitespace().collect();
        assert_eq!(f.len(), 2, "{l}");
        let size: u64 = f[1].parse().unwrap();
        // A padded slot.img: whole NAND pages.
        assert_eq!(size % 2048, 0, "{l}");
        assert!(
            ["normal", "debug", "lab", "lab-recorder", "lab-mitrace"].contains(&f[0]),
            "{l}"
        );
        assert!(!kinds.contains(&f[0]), "{} twice", f[0]);
        kinds.push(f[0]);
    }
    // The images that are built: the release, the debug image and the lab recorder image.
    for k in ["normal", "debug", "lab", "lab-recorder"] {
        assert!(kinds.contains(&k), "no baseline for {k}");
    }
    // An image of exactly its recorded size passes the committed gate.
    for (switches, kind) in [
        (&[][..], "normal"),
        (&["DTT_DEBUG_SDLOG"][..], "debug"),
        (&LAB[..], "lab"),
        (
            &["DTT_DEBUG_SDLOG", "DTT_DEBUG_LAB", "DTT_LAB_RECORDER"][..],
            "lab-recorder",
        ),
    ] {
        let size: u64 = file
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{kind} ")))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let (ok, out, err) = text(&gate(size, switches, None));
        assert!(
            ok && out.contains(&format!("{kind}: 0 KiB over its baseline")),
            "{out}{err}"
        );
    }
}
