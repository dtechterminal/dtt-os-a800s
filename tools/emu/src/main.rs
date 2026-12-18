use std::path::PathBuf;
use std::process::ExitCode;

use emu::nand::Nand;
use emu::qemu::Launch;
use emu::uboot::{SdCard, UBoot};
use emu::{linux_cmdline, phase0, stock, verify};

const USAGE: &str = "usage:
  dtt-emu verify --backup DIR --bad N,N --image FW_DR2800.bin --kernel zImage --work DIR [--verbose] [--watchdog]
      the whole first install on a copy of the owner's flash, with a report
  dtt-emu stock --backup DIR --bad N,N --kernel zImage --work DIR [--image FW_DR2800.bin] [--settle S] [--verbose]
      the owner's flash unmodified, no SD card: boot, clean reboot, boot (the baseline);
      --image: U-Boot's SD update with that stock-userland test image first, the card in for both boots
  dtt-emu flash --backup DIR --bad N,N -o flash.nand
      a flash file from a Phase 0 backup (bad blocks: absolute erase blocks)
  dtt-emu sd-update FLASH FW_DR2800.bin [--force]
      U-Boot's SD-card update on a flash file
  dtt-emu boot FLASH --kernel zImage [--verbose]
      power on: U-Boot bootcmd, then Linux in QEMU with the console on this terminal";

fn flag(a: &[String], name: &str) -> Option<String> {
    a.iter()
        .position(|x| x == name)
        .and_then(|i| a.get(i + 1))
        .cloned()
}

fn need(a: &[String], name: &str) -> Result<String, String> {
    flag(a, name).ok_or_else(|| format!("missing {name}\n{USAGE}"))
}

fn run(a: &[String]) -> Result<bool, String> {
    let qemu = PathBuf::from(std::env::var("QEMU").unwrap_or_else(|_| "qemu-system-arm".into()));
    match a.first().map(String::as_str) {
        Some("verify") => {
            let o = verify::Opts {
                backup: need(a, "--backup")?.into(),
                bad: verify::parse_blocks(&need(a, "--bad")?)?,
                image: need(a, "--image")?.into(),
                kernel: need(a, "--kernel")?.into(),
                work: need(a, "--work")?.into(),
                qemu,
                verbose: a.iter().any(|x| x == "--verbose"),
                watchdog: a.iter().any(|x| x == "--watchdog"),
            };
            Ok(verify::run(&o)?.fail == 0)
        }
        Some("stock") => {
            let o = verify::Opts {
                backup: need(a, "--backup")?.into(),
                bad: verify::parse_blocks(&need(a, "--bad")?)?,
                image: flag(a, "--image").map(PathBuf::from).unwrap_or_default(),
                kernel: need(a, "--kernel")?.into(),
                work: need(a, "--work")?.into(),
                qemu,
                verbose: a.iter().any(|x| x == "--verbose"),
                watchdog: false,
            };
            let settle = flag(a, "--settle")
                .map(|s| s.parse::<u64>().map_err(|e| format!("--settle: {e}")))
                .transpose()?
                .unwrap_or(90);
            Ok(stock::run(&o, std::time::Duration::from_secs(settle))?.fail == 0)
        }
        Some("flash") => {
            let out = PathBuf::from(need(a, "-o")?);
            let b = phase0::build(
                &PathBuf::from(need(a, "--backup")?),
                &out,
                &verify::parse_blocks(&need(a, "--bad")?)?,
            )?;
            println!(
                "{}: {} partitions, bad blocks {:?}",
                out.display(),
                b.parts.len(),
                b.bad
            );
            Ok(true)
        }
        Some("sd-update") => {
            let (fl, im) = (a.get(1).ok_or(USAGE)?, a.get(2).ok_or(USAGE)?);
            let nand = Nand::open(fl.as_ref()).map_err(|e| e.to_string())?;
            let img = std::fs::read(im).map_err(|e| e.to_string())?;
            let mut files = vec![("FW_DR2800.bin", &img[..])];
            if a.iter().any(|x| x == "--force") {
                files.push(("FORCEUPD.txt", b""));
            }
            let mut ub = UBoot::power_on(&nand)?;
            let r = ub.sd_update(&SdCard { files });
            for l in &ub.log {
                println!("{l}");
            }
            println!("writes: {:?}", ub.writes);
            println!("{:?}", r?);
            Ok(true)
        }
        Some("boot") => {
            let fl = PathBuf::from(a.get(1).ok_or(USAGE)?);
            let nand = Nand::open(&fl).map_err(|e| e.to_string())?;
            let mut ub = UBoot::power_on(&nand)?;
            let b = ub.boot()?;
            for l in &ub.log {
                eprintln!("u-boot> {l}");
            }
            let b = b.ok_or("U-Boot did not boot a kernel")?;
            let initrd =
                std::env::temp_dir().join(format!("dtt-emu-initrd-{}.img", std::process::id()));
            std::fs::write(&initrd, &b.initrd).map_err(|e| e.to_string())?;
            let l = Launch {
                qemu,
                kernel: need(a, "--kernel")?.into(),
                initrd,
                flash: fl,
                cmdline: linux_cmdline(&b.bootargs, None, a.iter().any(|x| x == "--verbose")),
                mem_mb: emu::qemu::GUEST_MEM_MB,
                watchdog: true,
                shell_socket: None,
                sd: None,
            };
            eprintln!("linux> {}", l.cmdline);
            // Interactive: QEMU with the console on this terminal.
            let st = std::process::Command::new(&l.qemu)
                .args(["-M", "virt,highmem=off", "-cpu", "cortex-a7", "-smp", "2"])
                .args(["-m", &format!("{}M", l.mem_mb)])
                .arg("-kernel")
                .arg(&l.kernel)
                .arg("-initrd")
                .arg(&l.initrd)
                .args(["-append", &l.cmdline])
                .arg("-drive")
                .arg(format!(
                    "file={},if=none,format=raw,id=flash,cache=writethrough",
                    l.flash.display()
                ))
                .args([
                    "-device",
                    "virtio-blk-device,drive=flash",
                    "-device",
                    "i6300esb",
                    "-action",
                    "watchdog=reset",
                ])
                .args([
                    "-no-reboot",
                    "-nodefaults",
                    "-nographic",
                    "-serial",
                    "mon:stdio",
                ])
                .status()
                .map_err(|e| e.to_string())?;
            Ok(st.success())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match run(&a) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("dtt-emu: {e}");
            ExitCode::from(2)
        }
    }
}
