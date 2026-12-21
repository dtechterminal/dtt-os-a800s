//! Forced restarts of a camera's chain, for bench runs: `recorderd run --lab-restart-front`
//! and `--lab-restart-rear` restart it on a schedule, as the engine's liveness check does
//! after a fault, and check after each one that the stream's feed takes frames again.
//!
//! A restart ([`crate::hal::EncoderControl::restart`]) is the one thing that tears a chain
//! down while the recorder runs, so it is what a feed thread has to survive: the VENC
//! channel under its descriptor is destroyed and a new one created. On the camera it takes
//! the camera's burn-in regions off and destroys them, stops and starts the whole chain of
//! that camera (sensor or decoder input, VIF, VPE or DIVP, every VENC channel of it), and
//! puts the regions back; the other camera is not touched. No frame of that camera is
//! encoded meanwhile: the frame ledger shows the hole as frames the encoder left out, and a
//! forced restart of the rear is a rear outage of that length (D18 forbids switching the
//! rear off as a policy, not this repair).
//!
//! No shipped recorder restarts on a schedule: only the options do it, and only the lab
//! launcher passes them on (README "Forced restarts").

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// When to restart: once, or `count` times `every_s` apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    /// Seconds from the start of the schedule to the first restart.
    pub first_s: u64,
    /// Seconds from one restart's start to the next one's.
    pub every_s: u64,
    /// How many restarts.
    pub count: u32,
}

/// Most restarts one schedule may ask for.
pub const MAX_COUNT: u32 = 1000;

impl Schedule {
    /// `S` (one restart, S seconds in) or `S,EVERY,COUNT` (COUNT restarts, the first S
    /// seconds in, then one every EVERY seconds). Whole seconds; EVERY at least 1, COUNT 1
    /// to [`MAX_COUNT`].
    pub fn parse(v: &str) -> Result<Self, String> {
        let bad = || {
            format!(
                "'{v}': want S or S,EVERY,COUNT (whole seconds; EVERY at least 1, COUNT 1 to {MAX_COUNT})"
            )
        };
        let n: Vec<u64> = v
            .split(',')
            .map(|p| p.trim().parse::<u64>())
            .collect::<Result<_, _>>()
            .map_err(|_| bad())?;
        match n[..] {
            [first_s] => Ok(Self {
                first_s,
                every_s: 1,
                count: 1,
            }),
            [first_s, every_s, count]
                if every_s >= 1 && (1..=u64::from(MAX_COUNT)).contains(&count) =>
            {
                Ok(Self {
                    first_s,
                    every_s,
                    count: count as u32,
                })
            }
            _ => Err(bad()),
        }
    }
}

/// How long after a restart began its stream's feed may take to deliver a frame again.
pub const RESUME_MS: u64 = 2000;

/// What a schedule of restarts found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Restarts made.
    pub done: u32,
    /// Restarts that returned an error.
    pub failed: u32,
    /// Restarts after which the feed took no frame within the bound.
    pub late: u32,
    /// The longest restart call, milliseconds.
    pub worst_restart_ms: u64,
    /// The longest time from a restart's start to the feed's next frame, milliseconds (of
    /// the restarts that were not late).
    pub worst_resume_ms: u64,
}

impl Outcome {
    /// Every restart worked and its stream delivered again in time.
    pub fn ok(&self) -> bool {
        self.failed == 0 && self.late == 0
    }
}

/// Sleeps until `at` in short steps; false if `stop` was set first.
fn sleep_until(at: Instant, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// Runs `schedule`: `restart` restarts the chain, `fed` reads how many access units the
/// stream's feed has taken ([`crate::ledger::FeedCounters::flow`]). After each restart it
/// waits until the feed has taken a frame that came after the restart returned, at most
/// `bound` from the restart's start, and logs one line (`what` names the option):
///
/// `recorderd: --lab-restart-rear: restart 3 of 20 took 612 ms; frames again 655 ms after it began`
///
/// and one at the end with the worst of each and how many failed or were late. Ends early
/// when `stop` is set.
pub fn run(
    what: &str,
    schedule: Schedule,
    mut restart: impl FnMut() -> io::Result<()>,
    fed: impl Fn() -> u64,
    bound: Duration,
    stop: &AtomicBool,
) -> Outcome {
    let t0 = Instant::now();
    let mut out = Outcome::default();
    for i in 0..schedule.count {
        let at = t0 + Duration::from_secs(schedule.first_s + u64::from(i) * schedule.every_s);
        if !sleep_until(at, stop) {
            break;
        }
        let n = i + 1;
        let began = Instant::now();
        let res = restart();
        let restart_ms = began.elapsed().as_millis() as u64;
        out.done += 1;
        out.worst_restart_ms = out.worst_restart_ms.max(restart_ms);
        // What the feed took up to here may be the old channel's last frames.
        let before = fed();
        if let Err(e) = res {
            out.failed += 1;
            eprintln!(
                "recorderd: {what}: restart {n} of {} FAILED after {restart_ms} ms: {e}",
                schedule.count
            );
            continue;
        }
        let resumed = loop {
            if fed() > before {
                break true;
            }
            if began.elapsed() >= bound || stop.load(Ordering::Relaxed) {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if resumed {
            let resume_ms = began.elapsed().as_millis() as u64;
            out.worst_resume_ms = out.worst_resume_ms.max(resume_ms);
            eprintln!(
                "recorderd: {what}: restart {n} of {} took {restart_ms} ms; frames again {resume_ms} ms after it began",
                schedule.count
            );
        } else if stop.load(Ordering::Relaxed) {
            break;
        } else {
            out.late += 1;
            eprintln!(
                "recorderd: {what}: restart {n} of {} took {restart_ms} ms; NO frames within {} ms of its beginning",
                schedule.count,
                bound.as_millis()
            );
        }
    }
    eprintln!(
        "recorderd: {what}: {} of {} restarts done, {} failed, {} without frames within {} ms; slowest restart {} ms, frames again after at most {} ms: {}",
        out.done,
        schedule.count,
        out.failed,
        out.late,
        bound.as_millis(),
        out.worst_restart_ms,
        out.worst_resume_ms,
        if out.ok() && out.done == schedule.count {
            "ok"
        } else {
            "NOT ok"
        }
    );
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    use super::*;

    #[test]
    fn schedules() {
        let s = |first_s, every_s, count| Schedule {
            first_s,
            every_s,
            count,
        };
        // The option as it was: one restart, S seconds in.
        assert_eq!(Schedule::parse("125"), Ok(s(125, 1, 1)));
        assert_eq!(Schedule::parse("60,20,20"), Ok(s(60, 20, 20)));
        assert_eq!(Schedule::parse(" 0, 1, 1000 "), Ok(s(0, 1, 1000)));
        for bad in [
            "",
            "on",
            "60,20",
            "60,0,20",
            "60,20,0",
            "60,20,1001",
            "60,20,20,1",
            "-1",
            "1.5",
            "60;20;20",
            "60,,20",
        ] {
            let e = Schedule::parse(bad).unwrap_err();
            assert!(e.contains("S,EVERY,COUNT"), "{bad}: {e}");
        }
    }

    /// Three restarts a second apart of a stream whose feed delivers again 60 ms after each:
    /// all in time, on schedule.
    #[test]
    fn restarts_run_on_schedule_and_see_the_frames_come_back() {
        let fed = Arc::new(AtomicU64::new(100));
        let stop = AtomicBool::new(false);
        let mut at = Vec::new();
        let t0 = Instant::now();
        let out = run(
            "--lab-restart-test",
            Schedule {
                first_s: 0,
                every_s: 1,
                count: 3,
            },
            || {
                at.push(t0.elapsed());
                // The restart itself, and the new channel's first frame 60 ms after it.
                std::thread::sleep(Duration::from_millis(30));
                let fed = fed.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(60));
                    fed.fetch_add(1, Ordering::Relaxed);
                });
                Ok(())
            },
            || fed.load(Ordering::Relaxed),
            Duration::from_millis(RESUME_MS),
            &stop,
        );
        assert_eq!((out.done, out.failed, out.late), (3, 0, 0), "{out:?}");
        assert!(out.ok());
        assert!((30..1000).contains(&out.worst_restart_ms), "{out:?}");
        assert!((90..1000).contains(&out.worst_resume_ms), "{out:?}");
        assert_eq!(at.len(), 3);
        for (i, t) in at.iter().enumerate() {
            let want = Duration::from_secs(i as u64);
            assert!(
                *t >= want && *t < want + Duration::from_millis(500),
                "{at:?}"
            );
        }
    }

    /// A restart that fails and one after which nothing comes are both counted, and the
    /// schedule goes on.
    #[test]
    fn a_failed_restart_and_a_silent_stream_are_counted() {
        let stop = AtomicBool::new(false);
        let mut n = 0;
        let out = run(
            "--lab-restart-test",
            Schedule {
                first_s: 0,
                every_s: 1,
                count: 2,
            },
            || {
                n += 1;
                if n == 1 {
                    Err(io::Error::other("MI_VENC_CreateChn failed: 0xa0022003"))
                } else {
                    Ok(())
                }
            },
            || 7,
            Duration::from_millis(150),
            &stop,
        );
        assert_eq!((out.done, out.failed, out.late), (2, 1, 1), "{out:?}");
        assert!(!out.ok());
        assert_eq!(out.worst_resume_ms, 0);
    }

    #[test]
    fn a_stop_ends_the_schedule() {
        let stop = AtomicBool::new(true);
        let out = run(
            "--lab-restart-test",
            Schedule {
                first_s: 3600,
                every_s: 1,
                count: 5,
            },
            || panic!("no restart after a stop"),
            || 0,
            Duration::from_millis(RESUME_MS),
            &stop,
        );
        assert_eq!(out, Outcome::default());
    }
}
