//! The bell that wakes the engine between two batches (`engine_batch_ms`, [`crate::tune`];
//! README "Engine in batches").
//!
//! A pipe: [`Bell::ring`] writes a byte, [`Bell::pass`] reads what is there and polls for
//! the next. Not `std::thread::park`, for two reasons. A ring has to survive until the engine
//! looks for it, and a channel the engine blocks on inside an input (a barrier of the card
//! writer) parks too and would use up an unpark that was meant for its queue. And the stop
//! signals ring from their handler, where `write(2)` is allowed and an unpark is not
//! documented to be.

use std::io;
use std::os::fd::{AsRawFd as _, OwnedFd, RawFd};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A bell. Any thread rings it, one thread waits for it.
#[derive(Debug)]
pub struct Bell {
    read: OwnedFd,
    write: OwnedFd,
}

fn nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor this module owns; F_GETFL and F_SETFL take no pointer.
    let ok = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    };
    if ok {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

impl Bell {
    /// A bell nobody has rung.
    pub fn new() -> io::Result<Self> {
        let (read, write) = io::pipe()?;
        let (read, write) = (OwnedFd::from(read), OwnedFd::from(write));
        nonblocking(read.as_raw_fd())?;
        nonblocking(write.as_raw_fd())?;
        // While the engine wakes for each input nobody clears, and the pipe fills: one page of
        // it is plenty. Refused, it is 64 KiB.
        #[cfg(target_os = "linux")]
        // SAFETY: fcntl on a descriptor of this function; F_SETPIPE_SZ takes no pointer.
        unsafe {
            libc::fcntl(write.as_raw_fd(), libc::F_SETPIPE_SZ, 4096);
        }
        Ok(Self { read, write })
    }

    /// Ends the wait of a [`Bell::pass`], the one under way or else the next. Never blocks, takes no lock
    /// and allocates nothing: one `write(2)`, async-signal-safe (it may set `errno`). A pipe
    /// that is full holds rings enough.
    pub fn ring(&self) {
        // SAFETY: one byte from a static, to a descriptor that lives as long as `self`.
        unsafe {
            libc::write(self.write.as_raw_fd(), b"!".as_ptr().cast(), 1);
        }
    }

    /// Waits for a ring that was not cleared yet, at most `limit` (rounded up to a
    /// millisecond). True: there is one. False: the time is over, or a signal came.
    fn wait(&self, limit: Duration) -> io::Result<bool> {
        let mut p = libc::pollfd {
            fd: self.read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = limit.as_nanos().div_ceil(1_000_000);
        let ms = libc::c_int::try_from(ms).unwrap_or(libc::c_int::MAX);
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut p, 1, ms) } {
            0 => Ok(false),
            n if n > 0 && p.revents & libc::POLLIN != 0 => Ok(true),
            n if n > 0 => Err(io::Error::other(format!("poll: revents {:#x}", p.revents))),
            _ => match io::Error::last_os_error() {
                e if e.kind() == io::ErrorKind::Interrupted => Ok(false),
                e => Err(e),
            },
        }
    }

    /// One pass of the waiter: takes the rings there are, has `look` take whatever they are
    /// about until there is nothing left, then waits for the next ring, at most `limit`, if
    /// `look` says so.
    ///
    /// No ring is lost between the last look and the wait, as long as who rings has made
    /// what it rings for visible before (sent the input, set the flag). A ring that was
    /// cleared was for something the looks behind the clear find. Something that came after the
    /// last look has its ring in the bell or still to come: nobody clears between that look
    /// and the wait, and the wait returns at once on a ring that is there. A ring too many
    /// costs one pass that finds nothing.
    pub fn pass(&self, limit: Duration, look: impl FnOnce() -> bool) -> io::Result<()> {
        self.clear();
        if look() {
            self.wait(limit)?;
        }
        Ok(())
    }

    /// Takes every ring there is.
    fn clear(&self) {
        let mut b = [0u8; 256];
        // SAFETY: reads into a buffer of that length; the descriptor does not block. A read
        // that fails or is short has left nothing (or the next wait says so again).
        while unsafe { libc::read(self.read.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) }
            == b.len() as isize
        {}
    }
}

/// The engine's bell, once [`crate::runner::run_threads`] has made it. Kept for the life of
/// the process: a signal may ring at any time.
static ENGINE: OnceLock<Bell> = OnceLock::new();

/// Times [`ring_engine`] was called.
static RINGS: AtomicU64 = AtomicU64::new(0);

/// The engine's bell, made if there is none yet.
pub fn engine() -> io::Result<&'static Bell> {
    if let Some(b) = ENGINE.get() {
        return Ok(b);
    }
    let b = Bell::new()?;
    Ok(ENGINE.get_or_init(|| b))
}

/// Has the engine look at its queue now instead of at the end of its batch. What it is to
/// find there must be in the queue already. Without a bell (no engine runs in batches yet, the
/// simulation) nothing happens. Async-signal-safe, as [`Bell::ring`].
pub fn ring_engine() {
    RINGS.fetch_add(1, Ordering::Relaxed);
    if let Some(b) = ENGINE.get() {
        b.ring();
    }
}

/// Times the engine was called so far.
pub fn rings() -> u64 {
    RINGS.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn a_ring_before_the_wait_ends_it_and_is_there_until_it_is_cleared() {
        let b = Bell::new().unwrap();
        assert!(!b.wait(Duration::from_millis(1)).unwrap(), "nobody rang");
        b.ring();
        let t0 = Instant::now();
        assert!(b.wait(LONG).unwrap());
        assert!(b.wait(LONG).unwrap(), "not cleared yet");
        assert!(t0.elapsed() < LONG / 2);
        b.clear();
        assert!(!b.wait(Duration::from_millis(1)).unwrap());
        // Nobody clears while the engine wakes for each input: a full pipe blocks no ring,
        // and one clear takes them all.
        for _ in 0..200_000 {
            b.ring();
        }
        assert!(b.wait(LONG).unwrap());
        b.clear();
        assert!(!b.wait(Duration::from_millis(1)).unwrap());
    }

    /// The moment a wake-up could be lost in: something comes, and is rung for, right after
    /// the last look found nothing.
    #[test]
    fn a_ring_between_the_last_look_and_the_wait_ends_the_wait() {
        let b = Bell::new().unwrap();
        b.ring();
        let t0 = Instant::now();
        b.pass(LONG, || {
            // Nothing found; now it comes.
            b.ring();
            true
        })
        .unwrap();
        assert!(t0.elapsed() < LONG / 2);
        // A ring that the look has answered does not end the next wait.
        b.pass(Duration::from_millis(1), || true).unwrap();
        assert!(!b.wait(Duration::from_millis(1)).unwrap());
        // And no wait if the look says so.
        b.pass(LONG, || false).unwrap();
        assert!(t0.elapsed() < LONG / 2);
    }

    #[test]
    fn a_ring_ends_a_wait_under_way() {
        let b = Arc::new(Bell::new().unwrap());
        let ringer = {
            let b = b.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                b.ring();
            })
        };
        let t0 = Instant::now();
        while !b.wait(LONG).unwrap() {}
        assert!(t0.elapsed() < LONG / 2);
        ringer.join().unwrap();
    }
}
