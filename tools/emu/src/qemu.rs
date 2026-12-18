//! Linux in QEMU (`virt`, Cortex-A7) on the emulator kernel (kernel/build.sh).
//! The flash file is a virtio disk that the patched nandsim uses as its backing
//! store, so whatever Linux writes is in the file when QEMU stops. Killing
//! QEMU is a power cut. A watchdog (i6300esb) reset or a reboot ends QEMU
//! (`-no-reboot`); the caller then powers the board on again through U-Boot.
//!
//! The test channel is the image's own serial console (`console::askfirst`,
//! the camera's debug path). After Enter, the shell is replaced by a
//! non-interactive `cat | sh` with echo off, so each command's output comes back
//! cleanly between markers.
//!
//! Firmware without a console shell (the stock one) gets the emulator's own
//! shell instead (`dtt_emu.shell=1`, guest/preinit), on a virtio console that
//! nothing else in the guest reads: the stock cardv reads the serial console.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Guest RAM. The camera leaves Linux about 110 MiB after its kernel, the
/// initrd and CMA (bootargs: LX_MEM less the mma heaps). The emulator kernel is
/// about 30 MiB larger than the stock one, so the guest gets more to match.
pub const GUEST_MEM_MB: u32 = 160;

pub struct Launch {
    pub qemu: PathBuf,
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub flash: PathBuf,
    pub cmdline: String,
    pub mem_mb: u32,
    /// An i6300esb watchdog; its reset ends QEMU like a reboot.
    pub watchdog: bool,
    /// A virtio console (hvc0) on this Unix socket, for the emulator's shell.
    pub shell_socket: Option<PathBuf>,
    /// The SD card image (src/sd.rs) as a second virtio disk, `vdb` in the
    /// guest; the flash stays `vda` (guest/preinit). verify checks both.
    pub sd: Option<PathBuf>,
}

pub struct Qemu {
    child: Child,
    /// Where commands go and where their output is read: the serial console,
    /// or the virtio console after [`Qemu::use_virtconsole`].
    stdin: Box<dyn Write + Send>,
    out: Arc<Mutex<Vec<u8>>>,
    serial: Arc<Mutex<Vec<u8>>>,
    cursor: usize,
    n: u32,
}

impl Qemu {
    pub fn start(l: &Launch, transcript: &Path) -> std::io::Result<Qemu> {
        let mut child = Command::new(&l.qemu)
            .args(["-M", "virt,highmem=off", "-cpu", "cortex-a7", "-smp", "2"])
            .args(["-m", &format!("{}M", l.mem_mb)])
            .arg("-kernel")
            .arg(&l.kernel)
            .arg("-initrd")
            .arg(&l.initrd)
            .args(["-append", &l.cmdline])
            // QEMU `virt` hands out virtio-mmio slots so that the device given
            // last is the guest's first (vda): the card goes before the flash,
            // which must stay vda (guest/preinit).
            .args(match &l.sd {
                Some(p) => vec![
                    "-drive".to_string(),
                    format!(
                        "file={},if=none,format=raw,id=sd,cache=writethrough",
                        p.display()
                    ),
                    "-device".into(),
                    "virtio-blk-device,drive=sd".into(),
                ],
                None => vec![],
            })
            .arg("-drive")
            .arg(format!(
                "file={},if=none,format=raw,id=flash,cache=writethrough",
                l.flash.display()
            ))
            .args(["-device", "virtio-blk-device,drive=flash"])
            .args(match &l.shell_socket {
                Some(p) => vec![
                    "-device".to_string(),
                    "virtio-serial-device".into(),
                    "-chardev".into(),
                    format!("socket,id=emush,path={},server=on,wait=off", p.display()),
                    "-device".into(),
                    "virtconsole,chardev=emush".into(),
                ],
                None => vec![],
            })
            .args(if l.watchdog {
                &["-device", "i6300esb", "-action", "watchdog=reset"][..]
            } else {
                &[][..]
            })
            .args([
                "-no-reboot",
                "-nodefaults",
                "-display",
                "none",
                "-serial",
                "stdio",
                "-monitor",
                "none",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin");
        let mut stdout = child.stdout.take().expect("stdout");
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink = out.clone();
        let mut log = std::fs::File::create(transcript)?;
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = log.write_all(&buf[..n]);
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Ok(Qemu {
            child,
            stdin: Box::new(stdin),
            serial: out.clone(),
            out,
            cursor: 0,
            n: 0,
        })
    }

    /// Moves the command channel to the virtio console on `path`; what comes
    /// back from it is also written to `log`.
    pub fn use_virtconsole(&mut self, path: &Path, log: &Path) -> Result<(), String> {
        let t0 = Instant::now();
        let stream = loop {
            match UnixStream::connect(path) {
                Ok(s) => break s,
                Err(e) if t0.elapsed() > Duration::from_secs(10) => {
                    return Err(format!("{}: {e}", path.display()));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        let mut rd = stream.try_clone().map_err(|e| e.to_string())?;
        let mut logf = std::fs::File::create(log).map_err(|e| e.to_string())?;
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink = out.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = rd.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = logf.write_all(&buf[..n]);
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        self.stdin = Box::new(stream);
        self.out = out;
        self.cursor = 0;
        Ok(())
    }

    fn text_from(&self, at: usize) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()[at..]).replace('\r', "")
    }

    /// Waits until `pat` appears after the cursor; returns everything up to and
    /// including it and moves the cursor past it.
    pub fn wait_for(&mut self, pat: &str, timeout: Duration) -> Result<String, String> {
        let t0 = Instant::now();
        loop {
            {
                let b = self.out.lock().unwrap();
                let hay = &b[self.cursor..];
                if let Some(i) = hay.windows(pat.len()).position(|w| w == pat.as_bytes()) {
                    let s = String::from_utf8_lossy(&hay[..i + pat.len()]).replace('\r', "");
                    self.cursor += i + pat.len();
                    return Ok(s);
                }
            }
            if let Ok(Some(st)) = self.child.try_wait() {
                return Err(format!(
                    "QEMU exited ({st}) before {pat:?}:\n{}",
                    self.tail(3000)
                ));
            }
            if t0.elapsed() > timeout {
                return Err(format!("timeout waiting for {pat:?}:\n{}", self.tail(3000)));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn tail(&self, n: usize) -> String {
        let s = self.text_from(0);
        s[s.len().saturating_sub(n)..].to_string()
    }

    pub fn send(&mut self, s: &str) -> std::io::Result<()> {
        self.stdin.write_all(s.as_bytes())?;
        self.stdin.flush()
    }

    /// Sends a line of input and pushes it all the way to the guest. QEMU's
    /// emulated UART holds the last few received bytes until more arrive, so a
    /// command sent on its own could sit unseen until the next one; trailing
    /// empty lines flush it (the shell ignores them).
    pub fn send_line(&mut self, s: &str) -> std::io::Result<()> {
        self.send(&format!("{s}\n{}", "\n".repeat(16)))
    }

    /// From the image's `askfirst` console to a clean command channel.
    pub fn attach_console(&mut self, timeout: Duration) -> Result<(), String> {
        self.wait_for("Please press Enter to activate this console.", timeout)?;
        self.send_line("").map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(500));
        self.send_line("stty -echo; exec sh -c 'cat | exec sh 2>&1'")
            .map_err(|e| e.to_string())?;
        self.probe_ready(timeout)
    }

    /// The emulator's own console shell (`dtt_emu.shell=1`, guest/preinit), for
    /// firmware that offers none.
    /// Probes rather than waiting for its banner: what the guest writes to
    /// hvc0 before the host end is connected may be lost.
    pub fn attach_emu_shell(&mut self, timeout: Duration) -> Result<(), String> {
        self.probe_ready(timeout)
    }

    fn probe_ready(&mut self, timeout: Duration) -> Result<(), String> {
        // Input typed while the login shell still had the tty in raw mode is not
        // line-delimited for `cat` (n_tty), so probe until a marker comes back.
        let t0 = Instant::now();
        for i in 0.. {
            self.send_line(&format!("\necho \"@@READY\"\"{i}@@\""))
                .map_err(|e| e.to_string())?;
            if self
                .wait_for(&format!("@@READY{i}@@"), Duration::from_secs(3))
                .is_ok()
            {
                return Ok(());
            }
            if t0.elapsed() > timeout {
                break;
            }
        }
        Err(format!("console did not answer:\n{}", self.tail(3000)))
    }

    /// Runs a command in the guest; returns its exit status and output.
    pub fn sh(&mut self, cmd: &str, timeout: Duration) -> Result<(i32, String), String> {
        self.n += 1;
        let n = self.n;
        let tag = format!("@@DTTEMU{n} ");
        // The serial console is shared with the kernel and the supervisor's
        // services, whose messages land between our output lines. So the output
        // goes to a file first and comes back with every line prefixed; lines
        // without the prefix are someone else's. Markers are split in the
        // command text so only the output contains them whole.
        let prefix = format!("@P{n}|");
        self.send_line(&format!(
            "{{ \n{cmd}\n}} >/tmp/.emu-out 2>&1 </dev/null; rc=$?; \
             sed 's/^/@P'{n}'|/' /tmp/.emu-out; echo \"@@DTT\"\"EMU{n} $rc@@\""
        ))
        .map_err(|e| e.to_string())?;
        let got = self.wait_for(&tag, timeout)?;
        let rest = self.wait_for("@@", Duration::from_secs(5))?;
        let code = rest.trim_end_matches("@@").trim().parse().unwrap_or(-1);
        let output: Vec<&str> = got
            .lines()
            .filter_map(|l| l.find(&prefix).map(|i| &l[i + prefix.len()..]))
            .collect();
        Ok((code, strip_ansi(&output.join("\n"))))
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Result<ExitStatus, String> {
        let t0 = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().map_err(|e| e.to_string())? {
                return Ok(st);
            }
            if t0.elapsed() > timeout {
                return Err(format!("QEMU still running after {timeout:?}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A power cut: QEMU stops at once; the flash file keeps what was written.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Everything the console printed since `start`.
    pub fn transcript(&self) -> String {
        String::from_utf8_lossy(&self.serial.lock().unwrap()).replace('\r', "")
    }
}

/// Drops terminal colour sequences (busybox `ls` colours its output on a tty).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' && it.peek() == Some(&'[') {
            it.next();
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl Drop for Qemu {
    fn drop(&mut self) {
        self.kill();
    }
}
