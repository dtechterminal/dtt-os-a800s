//! The vendor's exposure (AE) and white balance (AWB) runs: counted, paced in steady light, or
//! at rest in it (`ae` of [`crate::tune`]; README "Exposure runs").
//!
//! `libcus3a.so` runs both algorithms on its thread `3A_Proc` for every front frame, under its
//! one lock. It has two slots per algorithm, each a set of five words ([`Iface`]). Installed,
//! slot 0, the one the library starts with, holds the vendor's functions behind ours, and slot
//! 1 the same without a run: with it in use the library skips the algorithm, its statistics
//! and the write to the sensor. Pacing is switching between the two.
//!
//! What this relies on, read in the disassembly of `libcus3a.so` (build id [`BUILD_ID`]):
//!
//! - `CUS3A_SetAlgoAdaptor` takes the library's lock, calls the release of the slot in use if
//!   that one was initialised (status 1), clears the status and stores the new slot. The same
//!   slot again does nothing. `CUS3A_RegInterfaceEX` takes the lock, does the same release if
//!   the slot is the one in use, and copies the five words.
//! - `CUS3A_GetAlgoStatus` and `CUS3A_GetAlgoAdaptor` are plain reads.
//! - At the next frame the library initialises a slot whose status is 0 and runs it in that
//!   same frame. Without a run it initialises AE but not AWB, so a parked AWB keeps status 0.
//! - Init, release, run and ctrl are called with the lock held: ours call no function of the
//!   library that takes it.
//! - A setting made while the status is 0 does not reach the algorithm: `libmi_isp.so` then
//!   hands it to the kernel, which answers for it. Hence [`Pace3a::hold`] and [`Pace3a::set`].
//! - Destroying the VPE channel releases the slot in use, joins `3A_Proc` and clears both
//!   slots; creating it takes slot 0 into use with the vendor's functions. So every start of
//!   the front installs again, and should the library start anew under a running front, the
//!   slot in use is one that runs.
//!
//! Our slots keep the algorithm initialised across a switch: their release does nothing while
//! [`Pace3a`] itself switches (`SWITCHING`), and is the vendor's in every other case.

#![allow(non_snake_case)]

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{JoinHandle, Thread};
use std::time::Duration;

use serde_json::{Value, json};

use super::api::{Api, mi_group};
use crate::tune::{Ae, Tune};

/// Runs in a row with the exposure within 2 % before runs are left out.
const QUIET_RUNS: u32 = 15;
/// Runs in a row without new values before runs are left out. The kernel applies shutter and
/// gain at the frame each is due and sends both to the sensor only when an AE result comes, so
/// new values need the next runs.
const SETTLED_RUNS: u32 = 2;
/// In steady light every third frame has an AE run.
const EVERY: u64 = 3;
/// In steady light AWB runs this often.
const AWB_US: u64 = 200_000;
/// The vendor's AWB computes in every third call of its run.
const AWB_CALLS: u32 = 3;
/// `rest`: runs in a row with the exposure within 2 %, paced ones among them, before AE and
/// AWB rest: about two seconds after pacing began.
const REST_RUNS: u32 = QUIET_RUNS + 20;
/// At rest every so many frames have a run of both: three seconds. What the light does
/// meanwhile is seen by the looks ([`LOOK_EVERY`]), not by these runs.
const REST_EVERY: u64 = 90;
/// At rest the brightness is looked at every so many frames, as often as pacing has runs.
const LOOK_EVERY: u64 = 3;
/// Equal looks in a row after which the statistics count as standing still: no picture of a
/// sensor has the same histogram twice.
const STALE_LOOKS: u32 = 4;
/// No rest for this long after statistics that stood still or could not be read.
const STALE_US: u64 = 60_000_000;
/// Brightness classes of the statistics.
pub const CLASSES: usize = 128;
/// Without an AE run for this long after a switch back, while the library sees frames, pacing
/// ends until the next start of the front.
const GUARD_US: u64 = 500_000;
/// How long an install waits for each of its two steps.
const INSTALL_US: u64 = 2_000_000;
/// How long a hold waits for both algorithms to be initialised again.
const HOLD_US: u64 = 200_000;

/// Which algorithm, with the library's number for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algo {
    /// Exposure.
    Ae = 0,
    /// White balance.
    Awb = 1,
}

const BOTH: [Algo; 2] = [Algo::Ae, Algo::Awb];

type Init = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
type Release = unsafe extern "C" fn(*mut c_void);
type Run = unsafe extern "C" fn(*mut c_void, *const c_void, *mut u32);
type Ctrl = unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> i32;

/// One slot of the library: five words, the first passed to the others.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Iface {
    data: *mut c_void,
    init: Option<Init>,
    release: Option<Release>,
    run: Option<Run>,
    ctrl: Option<Ctrl>,
}

// SAFETY: addresses of the library's code and of its static data; the library calls them under
// its own lock from whichever thread.
unsafe impl Send for Iface {}
// SAFETY: as above.
unsafe impl Sync for Iface {}

/// The library's functions, or a model of them in the tests.
pub trait Cus3a: Send + Sync {
    /// The vendor's own algorithm.
    fn vendor(&self, algo: Algo) -> Iface;
    /// Copies `iface` into a slot. 0: done.
    fn register(&self, slot: u32, algo: Algo, iface: &Iface) -> i32;
    /// Takes a slot into use. 0: done.
    fn select(&self, slot: u32, algo: Algo) -> i32;
    /// The slot in use.
    fn slot(&self, algo: Algo) -> i32;
    /// 1: the slot in use is initialised.
    fn status(&self, algo: Algo) -> i32;
    /// Monotonic microseconds.
    fn now_us(&self) -> u64;
    /// Lets this thread sleep.
    fn sleep_us(&self, us: u64);
    /// The picture's brightness as the ISP counted it last: pixels per class, dark first.
    /// `false`: not to be had.
    fn brightness(&self, classes: &mut [u16; CLASSES]) -> bool;
}

/// A picture's brightness, to compare others with.
struct Light {
    /// Share of the pixels in this class or a darker one.
    below: [f32; CLASSES],
    /// In classes.
    mean: f32,
}

impl Light {
    /// `None`: nothing was counted.
    fn of(h: &[u16; CLASSES]) -> Option<Self> {
        let all: u32 = h.iter().map(|n| u32::from(*n)).sum();
        if all == 0 {
            return None;
        }
        let mut sum = 0u32;
        let mut below = [0.0; CLASSES];
        for (b, n) in below.iter_mut().zip(h) {
            sum += u32::from(*n);
            *b = sum as f32 / all as f32;
        }
        let mean = below.iter().map(|b| 1.0 - b).sum();
        Some(Self { below, mean })
    }

    /// How far the pixels of one picture are from those of the other, in classes on average:
    /// a picture that is all a class brighter has 1, and so has one where a tenth is ten
    /// classes brighter. Unlike the means it does not let bright and dark spots cancel out.
    fn far(&self, other: &Self) -> f32 {
        let pairs = self.below.iter().zip(&other.below);
        pairs.map(|(a, b)| (a - b).abs()).sum()
    }

    /// How far is a change: 3 % of the brightness, and a quarter of a class in the dark.
    fn limit(&self) -> f32 {
        0.25 + self.mean * 0.03
    }
}

/// Why the vendor's algorithms run as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// `ae` was `off` when the front started.
    Off = 0,
    /// A function is missing.
    Missing = 1,
    /// Another build of the library.
    Identity = 2,
    /// A slot, or an algorithm, is not as the library leaves them.
    Slots = 3,
    /// The algorithms did not start within [`INSTALL_US`].
    Timeout = 4,
    /// A call into the library failed.
    Refused = 5,
    /// The front is being stopped.
    Stopped = 6,
    /// The library was started anew with the front running (a call that sets the VPE channel
    /// up again does that): the slots are the vendor's.
    Reset = 7,
}

const WHY: [&str; 8] = [
    "ae was off at the start",
    "a function of libcus3a.so is missing",
    "another build of libcus3a.so",
    "the slots are not as expected",
    "the algorithms did not start in time",
    "libcus3a.so refused a slot",
    "the front is stopped",
    "libcus3a.so was started anew while the front ran",
];

/// The slot with the run: the one the library starts with.
const RUNS: u32 = 0;
/// The slot without.
const PARKED: u32 = 1;

const VENDOR: u8 = 0;
const INSTALLING: u8 = 1;
const INSTALLED: u8 = 2;

/// One algorithm behind our slots.
struct Side {
    /// The vendor's functions, from the first install on.
    real: OnceLock<Iface>,
    /// The vendor's init ran and its release has not. Written under the library's lock.
    ready: AtomicBool,
}

impl Side {
    const fn new() -> Self {
        Self {
            real: OnceLock::new(),
            ready: AtomicBool::new(false),
        }
    }

    unsafe fn init(&self, param: *mut c_void) -> i32 {
        if self.ready.load(Ordering::Acquire) {
            return 0;
        }
        let Some((r, init)) = self.real.get().and_then(|r| Some((r, r.init?))) else {
            return 0;
        };
        // SAFETY: the vendor's init with its own data and the parameter the library gave us.
        let ret = unsafe { init(r.data, param) };
        self.ready.store(true, Ordering::Release);
        ret
    }

    unsafe fn release(&self) {
        if SWITCHING.get() || !self.ready.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Some((r, release)) = self.real.get().and_then(|r| Some((r, r.release?))) {
            // SAFETY: the vendor's release with its own data, once per init.
            unsafe { release(r.data) };
        }
    }

    unsafe fn run(&self, info: *const c_void, result: *mut u32) {
        if let Some((r, run)) = self.real.get().and_then(|r| Some((r, r.run?))) {
            // SAFETY: the vendor's run with its own data and the library's arguments.
            unsafe { run(r.data, info, result) };
        }
    }

    unsafe fn ctrl(&self, cmd: u32, param: *mut c_void) -> i32 {
        match self.real.get().and_then(|r| Some((r, r.ctrl?))) {
            // SAFETY: the vendor's ctrl with its own data and the library's arguments.
            Some((r, ctrl)) => unsafe { ctrl(r.data, cmd, param) },
            None => 0,
        }
    }
}

thread_local! {
    /// This thread is switching slots: the release the library calls meanwhile is a no-op.
    static SWITCHING: Cell<bool> = const { Cell::new(false) };
}

/// Where the pacer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Every frame has its runs.
    Full,
    /// AE's run is left out until then.
    Parked { until: u64 },
    /// The same for longer, with looks at the brightness meanwhile.
    Resting { until: u64 },
    /// AE is back in since then, `runs` runs had been before.
    Awake { since: u64, runs: u32 },
}

/// The light a rest began in.
struct Rest {
    light: Light,
    /// AWB's gains.
    gains: [u32; 3],
    /// The last look, and how many in a row were the same.
    last: [u16; CLASSES],
    same: u32,
}

/// What a look found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// The light the rest began in.
    Same,
    /// Another.
    Changed,
    /// Nothing that can be used.
    Nothing,
}

/// The pacer's side of the slots, under [`Pace3a::ctl`].
struct Ctl {
    phase: Phase,
    /// The slot with the run is in use, by [`Algo`].
    on: [bool; 2],
    /// AWB comes back in with this many more AE runs.
    awb_in: u32,
    /// AWB runs when it came back in.
    awb_seen: u32,
    /// AE runs, and the time of the last one, when it was last parked.
    parked_at: (u32, u64),
    /// Of how many frames one was to have a run then.
    parked_every: u64,
    /// While AE and AWB rest, their runs in between included.
    rest: Option<Box<Rest>>,
    /// No rest before then.
    no_rest_until: u64,
    thread: Option<JoinHandle<()>>,
}

/// A setting to be made once more ([`Pace3a::set`]).
type Again = Box<dyn FnOnce() + Send>;

/// The exposure and white balance runs of the front camera, one per process: the library
/// keeps its address.
pub struct Pace3a {
    tune: &'static Tune,
    lib: OnceLock<Box<dyn Cus3a>>,
    ae: Side,
    awb: Side,
    /// Held by an install, a switch and a stop; never by the library's callbacks.
    ctl: Mutex<Ctl>,
    /// To wake the pacer.
    pacer: Mutex<Option<Thread>>,
    /// Counts the starts and stops of the front: an install and a pacer of an earlier one end.
    start: AtomicU32,
    state: AtomicU8,
    why: AtomicU8,
    /// Installed once in this process: later starts install again, whatever `ae` is by then.
    keep: AtomicBool,
    /// The `ae` last seen by [`Pace3a::mode_changed`].
    seen_mode: AtomicU8,
    /// Calls inside [`Pace3a::hold`].
    holding: AtomicU32,
    /// What was set while an algorithm was not initialised, to be set again by the pacer once
    /// both are: before it parks anything, for a hold starts the count of steady runs anew.
    again: Mutex<Option<Again>>,
    /// The guard ended pacing for this start.
    tripped: AtomicBool,
    pacing: AtomicBool,
    period_us: AtomicU64,

    /// The result last let through (words 2 to 7), and the reference exposure.
    last: [AtomicU32; 6],
    reference: AtomicU64,
    ae_last_us: AtomicU64,
    quiet: AtomicU32,
    settled: AtomicU32,
    /// AWB's gains of its last result: red, green, blue.
    gains: [AtomicU32; 3],

    ae_runs: AtomicU32,
    ae_changed: AtomicU32,
    ae_same: AtomicU32,
    ae_skipped: AtomicU32,
    awb_runs: AtomicU32,
    awb_computed: AtomicU32,
    parks: AtomicU32,
    holds: AtomicU32,
    late: AtomicU32,
    guard: AtomicU32,
    rests: AtomicU32,
    looks: AtomicU32,
    /// Microseconds the looks took, all together and the longest.
    look_us: AtomicU32,
    look_max_us: AtomicU32,
    /// Rests ended by the light, by AWB's gains, by statistics that cannot be used.
    woke_light: AtomicU32,
    woke_colour: AtomicU32,
    woke_blind: AtomicU32,
    /// Of the last look, in thousandths of a class: the mean, how far from the rest's
    /// beginning, and the farthest that was no change.
    mean: AtomicU32,
    far: AtomicU32,
    far_max: AtomicU32,
}

fn add(c: &AtomicU32) {
    c.fetch_add(1, Ordering::Relaxed);
}

fn get(c: &AtomicU32) -> u32 {
    c.load(Ordering::Relaxed)
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Both algorithms are initialised.
fn up(lib: &dyn Cus3a) -> bool {
    BOTH.iter().all(|a| lib.status(*a) == 1)
}

/// `a` is within 2 % of `b`.
fn near(a: u64, b: u64) -> bool {
    a.abs_diff(b).saturating_mul(50) <= b
}

// The library's callbacks. They run on its thread under its lock: atomics only, and nothing in
// them can panic. `data` is the `Pace3a` registered, which is never freed.

unsafe extern "C" fn ae_init(data: *mut c_void, param: *mut c_void) -> i32 {
    // SAFETY: see above.
    unsafe { (*data.cast::<Pace3a>()).ae.init(param) }
}

unsafe extern "C" fn ae_release(data: *mut c_void) {
    // SAFETY: see above.
    unsafe { (*data.cast::<Pace3a>()).ae.release() }
}

unsafe extern "C" fn ae_run(data: *mut c_void, info: *const c_void, result: *mut u32) {
    // SAFETY: see above; an AE result has 15 words.
    unsafe {
        let p = &*data.cast::<Pace3a>();
        p.ae.run(info, result);
        p.after_ae(result.cast::<[u32; 8]>().as_mut());
    }
}

unsafe extern "C" fn ae_ctrl(data: *mut c_void, cmd: u32, param: *mut c_void) -> i32 {
    // SAFETY: see above.
    unsafe { (*data.cast::<Pace3a>()).ae.ctrl(cmd, param) }
}

unsafe extern "C" fn awb_init(data: *mut c_void, param: *mut c_void) -> i32 {
    // SAFETY: see above.
    unsafe { (*data.cast::<Pace3a>()).awb.init(param) }
}

unsafe extern "C" fn awb_release(data: *mut c_void) {
    // SAFETY: see above.
    unsafe { (*data.cast::<Pace3a>()).awb.release() }
}

unsafe extern "C" fn awb_run(data: *mut c_void, info: *const c_void, result: *mut u32) {
    // SAFETY: see above. An AWB result has 6 words, so only the first two are looked at.
    unsafe {
        let p = &*data.cast::<Pace3a>();
        add(&p.awb_runs);
        let calls = if p.pacing.load(Ordering::Relaxed) {
            AWB_CALLS
        } else {
            1
        };
        for _ in 0..calls {
            p.awb.run(info, result);
            if !result.is_null() && *result.add(1) != 0 {
                add(&p.awb_computed);
                for (i, g) in p.gains.iter().enumerate() {
                    g.store(*result.add(2 + i), Ordering::Relaxed);
                }
                break;
            }
        }
    }
}

unsafe extern "C" fn awb_ctrl(data: *mut c_void, cmd: u32, param: *mut c_void) -> i32 {
    // SAFETY: see above.
    unsafe { (*data.cast::<Pace3a>()).awb.ctrl(cmd, param) }
}

/// Ends a [`Pace3a::hold`], also when its call panics.
struct Held<'a>(&'a Pace3a);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let p = self.0;
        // What was set may move the exposure: steady starts anew.
        p.quiet.store(0, Ordering::Relaxed);
        p.holding.fetch_sub(1, Ordering::SeqCst);
        p.wake();
    }
}

impl Pace3a {
    /// Nothing installed. Leaked: one per process, and the library may keep its address.
    pub fn new(tune: &'static Tune) -> &'static Self {
        Box::leak(Box::new(Self {
            tune,
            lib: OnceLock::new(),
            ae: Side::new(),
            awb: Side::new(),
            ctl: Mutex::new(Ctl {
                phase: Phase::Full,
                on: [true; 2],
                awb_in: 0,
                awb_seen: 0,
                parked_at: (0, 0),
                parked_every: EVERY,
                rest: None,
                no_rest_until: 0,
                thread: None,
            }),
            pacer: Mutex::new(None),
            start: AtomicU32::default(),
            state: AtomicU8::new(VENDOR),
            why: AtomicU8::new(Why::Off as u8),
            keep: AtomicBool::new(false),
            seen_mode: AtomicU8::new(tune.ae() as u8),
            holding: AtomicU32::default(),
            again: Mutex::new(None),
            tripped: AtomicBool::new(false),
            pacing: AtomicBool::new(false),
            period_us: AtomicU64::new(33_333),
            last: Default::default(),
            reference: AtomicU64::new(0),
            ae_last_us: AtomicU64::new(0),
            quiet: AtomicU32::default(),
            settled: AtomicU32::default(),
            gains: Default::default(),
            ae_runs: AtomicU32::default(),
            ae_changed: AtomicU32::default(),
            ae_same: AtomicU32::default(),
            ae_skipped: AtomicU32::default(),
            awb_runs: AtomicU32::default(),
            awb_computed: AtomicU32::default(),
            parks: AtomicU32::default(),
            holds: AtomicU32::default(),
            late: AtomicU32::default(),
            guard: AtomicU32::default(),
            rests: AtomicU32::default(),
            looks: AtomicU32::default(),
            look_us: AtomicU32::default(),
            look_max_us: AtomicU32::default(),
            woke_light: AtomicU32::default(),
            woke_colour: AtomicU32::default(),
            woke_blind: AtomicU32::default(),
            mean: AtomicU32::default(),
            far: AtomicU32::default(),
            far_max: AtomicU32::default(),
        }))
    }

    /// What our AE run does with the vendor's result.
    fn after_ae(&self, result: Option<&mut [u32; 8]>) {
        add(&self.ae_runs);
        if let Some(lib) = self.lib.get() {
            self.ae_last_us.store(lib.now_us(), Ordering::Relaxed);
        }
        let Some([_, change, values @ ..]) = result else {
            return;
        };
        let exposure = u64::from(values[0])
            .saturating_mul(u64::from(values[1]))
            .saturating_mul(u64::from(values[2]));
        if get(&self.quiet) > 0 && near(exposure, self.reference.load(Ordering::Relaxed)) {
            add(&self.quiet);
        } else {
            self.reference.store(exposure, Ordering::Relaxed);
            self.quiet.store(1, Ordering::Relaxed);
        }
        if *change == 0 {
            add(&self.settled);
            return;
        }
        add(&self.ae_changed);
        let same = self.last.iter().zip(&*values).all(|(l, v)| get(l) == *v);
        if same {
            add(&self.ae_same);
            add(&self.settled);
        } else {
            for (l, v) in self.last.iter().zip(&*values) {
                l.store(*v, Ordering::Relaxed);
            }
            self.settled.store(0, Ordering::Relaxed);
        }
    }

    /// A slot of ours, with the run or without.
    fn ours(&self, algo: Algo, run: bool) -> Iface {
        let data = std::ptr::from_ref(self).cast_mut().cast();
        match algo {
            Algo::Ae => Iface {
                data,
                init: Some(ae_init),
                release: Some(ae_release),
                run: run.then_some(ae_run),
                ctrl: Some(ae_ctrl),
            },
            Algo::Awb => Iface {
                data,
                init: Some(awb_init),
                release: Some(awb_release),
                run: run.then_some(awb_run),
                ctrl: Some(awb_ctrl),
            },
        }
    }

    fn side(&self, algo: Algo) -> &Side {
        match algo {
            Algo::Ae => &self.ae,
            Algo::Awb => &self.awb,
        }
    }

    fn installed(&self) -> bool {
        self.state.load(Ordering::SeqCst) == INSTALLED
    }

    /// Whether the next start of the front installs the slots: `ae` is not `off`, or they were
    /// installed before in this process.
    pub fn wanted(&self) -> bool {
        self.tune.ae() != Ae::Off || self.keep.load(Ordering::SeqCst)
    }

    /// The front starts: what [`Pace3a::install`] takes.
    pub fn begin(&self) -> u32 {
        self.start.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    /// Puts our slots in, after the front's VPE channel was created and before the IQ file is
    /// loaded: the vendor's algorithms start anew, without the settings made before. Takes a
    /// few frames; gives up, with the vendor's own back in use, after at most twice
    /// [`INSTALL_US`], and at once when the front is stopped. Without [`Pace3a::wanted`]
    /// nothing is done, and `open`, which finds the library's functions, is not called.
    pub fn install(
        &'static self,
        start: u32,
        fps: u32,
        open: impl FnOnce() -> Result<Box<dyn Cus3a>, Why>,
    ) {
        if !self.wanted() {
            return;
        }
        let mut c = locked(&self.ctl);
        if self.start.load(Ordering::SeqCst) != start || self.installed() {
            return;
        }
        self.state.store(INSTALLING, Ordering::SeqCst);
        c.phase = Phase::Full;
        c.on = [true; 2];
        c.rest = None;
        c.no_rest_until = 0;
        self.period_us
            .store(1_000_000 / u64::from(fps.max(1)), Ordering::Relaxed);
        self.tripped.store(false, Ordering::SeqCst);
        self.pacing.store(false, Ordering::SeqCst);
        self.quiet.store(0, Ordering::Relaxed);
        self.settled.store(0, Ordering::Relaxed);
        let lib = match self.lib.get() {
            Some(l) => Ok(l),
            None => open().map(|l| self.lib.get_or_init(|| l)),
        };
        if let Err(why) = lib.and_then(|l| self.put_in(start, l.as_ref())) {
            self.why.store(why as u8, Ordering::SeqCst);
            self.state.store(VENDOR, Ordering::SeqCst);
            if why != Why::Stopped {
                eprintln!("recorderd: 3a: vendor: {}", WHY[why as usize]);
            }
            return;
        }
        self.keep.store(true, Ordering::SeqCst);
        self.state.store(INSTALLED, Ordering::SeqCst);
        eprintln!("recorderd: 3a: slots installed, ae={}", self.mode());
        let spawned = std::thread::Builder::new()
            .name("pace3a".into())
            .spawn(move || self.pace(start));
        match spawned {
            Ok(t) => {
                *locked(&self.pacer) = Some(t.thread().clone());
                c.thread = Some(t);
            }
            Err(e) => {
                self.tripped.store(true, Ordering::SeqCst);
                eprintln!("recorderd: 3a: no pacing, its thread did not start: {e}");
            }
        }
    }

    /// The steps of an install. On an error every algorithm is back on the vendor's own slot,
    /// except when the front is being stopped, which clears the slots anyway.
    fn put_in(&self, start: u32, lib: &dyn Cus3a) -> Result<(), Why> {
        let wait = |done: &dyn Fn() -> bool| {
            let end = lib.now_us().saturating_add(INSTALL_US);
            loop {
                if self.start.load(Ordering::SeqCst) != start {
                    return Err(Why::Stopped);
                }
                if done() {
                    return Ok(());
                }
                if lib.now_us() >= end {
                    return Err(Why::Timeout);
                }
                lib.sleep_us(5_000);
            }
        };
        wait(&|| up(lib))?;
        for a in BOTH {
            let v = lib.vendor(a);
            let whole = !v.data.is_null()
                && v.init.is_some()
                && v.release.is_some()
                && v.run.is_some()
                && v.ctrl.is_some();
            let real = self.side(a).real.get_or_init(|| v);
            if !whole || real.data != v.data || lib.slot(a) != 0 {
                return Err(Why::Slots);
            }
        }
        for a in BOTH {
            if lib.register(PARKED, a, &self.ours(a, false)) != 0 {
                return Err(Why::Refused);
            }
        }
        let (ae, awb) = (get(&self.ae_runs), get(&self.awb_runs));
        let mut put = [false; 2];
        let mut res = Ok(());
        for a in BOTH {
            // The library releases the vendor's algorithm here; our init starts it again.
            self.side(a).ready.store(false, Ordering::Release);
            if lib.register(RUNS, a, &self.ours(a, true)) != 0 {
                res = Err(Why::Refused);
                break;
            }
            put[a as usize] = true;
        }
        let res = res.and_then(|()| {
            wait(&|| up(lib) && get(&self.ae_runs) != ae && get(&self.awb_runs) != awb)
        });
        if res.is_err() && res != Err(Why::Stopped) {
            for a in BOTH {
                if let Some(v) = self.side(a).real.get()
                    && put[a as usize]
                {
                    lib.register(RUNS, a, v);
                }
            }
        }
        res
    }

    /// Takes the slot with or without the run into use, if it is not. `false`: the library
    /// refused.
    fn switch(&self, c: &mut Ctl, algo: Algo, on: bool) -> bool {
        if c.on[algo as usize] == on {
            return true;
        }
        let Some(lib) = self.lib.get() else {
            return false;
        };
        SWITCHING.set(true);
        let r = lib.select(if on { RUNS } else { PARKED }, algo);
        SWITCHING.set(false);
        if r == 0 {
            c.on[algo as usize] = on;
        }
        r == 0
    }

    /// Both algorithms run for every frame again.
    fn full(&self, c: &mut Ctl) -> bool {
        c.phase = Phase::Full;
        c.rest = None;
        self.pacing.store(false, Ordering::SeqCst);
        // Both, also when the first is refused.
        let ae = self.switch(c, Algo::Ae, true);
        self.switch(c, Algo::Awb, true) && ae
    }

    /// Ends pacing for this start. Returns as [`Pace3a::step`] does.
    fn trip(&self, c: &mut Ctl, now: u64, why: &str) -> Option<u64> {
        self.tripped.store(true, Ordering::SeqCst);
        add(&self.guard);
        eprintln!("recorderd: 3a: {why}: every frame has its runs until the front starts again");
        self.unpaced(c, now)
    }

    /// Every frame has its runs; if the library refuses that, again in half a second.
    fn unpaced(&self, c: &mut Ctl, now: u64) -> Option<u64> {
        (!self.full(c)).then_some(now + GUARD_US)
    }

    /// Whether the slots are still ours. If the library was started anew, it has released what
    /// our init started, or uses the slot with the run while AE is parked: the vendor's
    /// functions are in it.
    fn ours_still(&self, c: &Ctl) -> bool {
        let Some(lib) = self.lib.get().filter(|_| self.installed()) else {
            return false;
        };
        let parked = !c.on[Algo::Ae as usize];
        if self.ae.ready.load(Ordering::Acquire) && (!parked || lib.slot(Algo::Ae) == PARKED as i32)
        {
            return true;
        }
        for a in BOTH {
            // For a switch that crossed the restart; else it is in use already.
            lib.select(RUNS, a);
        }
        self.pacing.store(false, Ordering::SeqCst);
        self.why.store(Why::Reset as u8, Ordering::SeqCst);
        self.state.store(VENDOR, Ordering::SeqCst);
        eprintln!("recorderd: 3a: vendor: {}", WHY[Why::Reset as usize]);
        false
    }

    /// The brightness now, with its histogram; `None` if it cannot be had.
    fn light(&self) -> Option<(Light, [u16; CLASSES])> {
        let lib = self.lib.get()?;
        let mut h = [0; CLASSES];
        let t = lib.now_us();
        let got = lib.brightness(&mut h);
        let us = lib.now_us().saturating_sub(t) as u32;
        add(&self.looks);
        self.look_us.fetch_add(us, Ordering::Relaxed);
        self.look_max_us.fetch_max(us, Ordering::Relaxed);
        let light = got.then(|| Light::of(&h)).flatten()?;
        let mean = (light.mean * 1000.0) as u32;
        self.mean.store(mean, Ordering::Relaxed);
        Some((light, h))
    }

    /// Compares the brightness with the one the rest began in.
    fn compare(&self, rest: &mut Rest) -> Seen {
        let Some((light, h)) = self.light() else {
            return Seen::Nothing;
        };
        rest.same = if h == rest.last { rest.same + 1 } else { 0 };
        rest.last = h;
        if rest.same >= STALE_LOOKS {
            return Seen::Nothing;
        }
        let far = rest.light.far(&light);
        let thousandths = (far * 1000.0) as u32;
        self.far.store(thousandths, Ordering::Relaxed);
        if far > rest.light.limit() {
            return Seen::Changed;
        }
        self.far_max.fetch_max(thousandths, Ordering::Relaxed);
        Seen::Same
    }

    /// Whether AE and AWB rest from here on, or go on resting: `ae=rest`, the exposure steady
    /// for [`REST_RUNS`], AWB's gains within 1 % and the brightness there to be looked at.
    fn rests(&self, c: &mut Ctl, now: u64) -> bool {
        if self.tune.ae() != Ae::Rest || get(&self.quiet) < REST_RUNS || now < c.no_rest_until {
            c.rest = None;
            return false;
        }
        let gains = [0, 1, 2].map(|i| get(&self.gains[i]));
        if let Some(rest) = &c.rest {
            let same = |(a, b): (&u32, &u32)| u64::from(a.abs_diff(*b)) * 100 <= u64::from(*b);
            if gains.iter().zip(&rest.gains).all(same) {
                return true;
            }
            add(&self.woke_colour);
            self.end_rest(c);
            return false;
        }
        let Some((light, last)) = self.light() else {
            c.no_rest_until = now + STALE_US;
            return false;
        };
        c.rest = Some(Box::new(Rest {
            light,
            gains,
            last,
            same: 0,
        }));
        add(&self.rests);
        true
    }

    /// Back to pacing: a new rest needs as many quiet runs as the first did after that.
    fn end_rest(&self, c: &mut Ctl) {
        c.rest = None;
        self.quiet.fetch_min(QUIET_RUNS, Ordering::Relaxed);
    }

    /// One look of the pacer. Returns when it wants the next one (`None`: when woken).
    fn step(&self, now: u64) -> Option<u64> {
        let mut guard = locked(&self.ctl);
        let c = &mut *guard;
        let lib = self.lib.get()?;
        if !self.ours_still(c) {
            return None;
        }
        let paces = matches!(self.tune.ae(), Ae::Pace | Ae::Rest)
            && self.holding.load(Ordering::SeqCst) == 0
            && !self.tripped.load(Ordering::SeqCst);
        if !paces {
            return self.unpaced(c, now);
        }
        let period = self.period_us.load(Ordering::Relaxed);
        let half = period / 2;
        let runs = get(&self.ae_runs);
        let last = self.ae_last_us.load(Ordering::Relaxed);
        if let Phase::Resting { until } = c.phase {
            if now < until
                && self.tune.ae() == Ae::Rest
                && let Some(rest) = c.rest.as_mut()
            {
                let seen = self.compare(rest);
                if seen == Seen::Same {
                    return Some((now + LOOK_EVERY * period).min(until));
                }
                if seen == Seen::Changed {
                    add(&self.woke_light);
                } else {
                    add(&self.woke_blind);
                    c.no_rest_until = now + STALE_US;
                }
                self.end_rest(c);
            }
            c.phase = Phase::Parked { until: now };
        }
        match c.phase {
            Phase::Parked { until } if now < until => return Some(until),
            Phase::Parked { .. } | Phase::Resting { .. } => {
                c.awb_in = c.awb_in.saturating_sub(1);
                let mut ok = self.switch(c, Algo::Ae, true);
                if c.awb_in == 0 && !c.on[Algo::Awb as usize] {
                    c.awb_seen = get(&self.awb_runs);
                    ok &= self.switch(c, Algo::Awb, true);
                }
                if !ok {
                    return self.trip(c, now, "a slot was refused");
                }
                c.phase = Phase::Awake { since: now, runs };
                // Half a frame after the run this is for.
                return Some((last + EVERY * period + half).max(now + half));
            }
            Phase::Awake { since, runs: seen } if runs == seen => {
                if now.saturating_sub(since) >= GUARD_US {
                    if lib.status(Algo::Ae) == 1 {
                        return self.trip(c, now, "no exposure run although frames come");
                    }
                    // Not initialised again: the library saw no frame.
                    c.phase = Phase::Awake { since: now, runs };
                }
                return Some(now + period);
            }
            Phase::Awake { .. } => {
                let (at_runs, at) = c.parked_at;
                let frames = (last.saturating_sub(at) + half) / period.max(1);
                // More: the frames stopped meanwhile.
                if frames <= c.parked_every + EVERY {
                    let skipped = (frames as u32).saturating_sub(runs.wrapping_sub(at_runs));
                    self.ae_skipped.fetch_add(skipped, Ordering::Relaxed);
                }
            }
            Phase::Full => {}
        }
        let more = QUIET_RUNS
            .saturating_sub(get(&self.quiet))
            .max(SETTLED_RUNS.saturating_sub(get(&self.settled)));
        if more > 0 {
            if !self.full(c) {
                return self.trip(c, now, "a slot was refused");
            }
            let wait = u64::from(more) * period;
            return Some((last + wait + half).max(now + wait - half));
        }
        if !self.pacing.swap(true, Ordering::SeqCst) {
            // It ran for every frame until now.
            c.awb_seen = get(&self.awb_runs).wrapping_sub(1);
        }
        let every = if self.rests(c, now) {
            REST_EVERY
        } else {
            EVERY
        };
        let mut ok = self.switch(c, Algo::Ae, false);
        // Back in for a run it has not had yet: it stays.
        if c.on[Algo::Awb as usize] && get(&self.awb_runs) != c.awb_seen {
            ok &= self.switch(c, Algo::Awb, false);
            c.awb_in = (AWB_US / (EVERY * period).max(1)).max(1) as u32;
        }
        if !ok {
            return self.trip(c, now, "a slot was refused");
        }
        add(&self.parks);
        c.parked_at = (runs, last);
        c.parked_every = every;
        let until = (last + (every - 1) * period + half).max(now + half);
        if c.rest.is_some() {
            // AWB with the next AE run.
            c.awb_in = 1;
            c.phase = Phase::Resting { until };
            return Some((now + LOOK_EVERY * period).min(until));
        }
        c.phase = Phase::Parked { until };
        Some(until)
    }

    /// What waits to be set again, then [`Pace3a::step`]. Returns as that does.
    fn look(&self, now: u64) -> Option<u64> {
        let waits = self.set_again();
        let next = self.step(now);
        if !waits {
            return next;
        }
        let soon = now + self.period_us.load(Ordering::Relaxed);
        Some(next.map_or(soon, |n| n.min(soon)))
    }

    /// Sets what waits in `again`, if both algorithms are initialised. `true`: it still waits.
    fn set_again(&self) -> bool {
        let f = {
            let mut again = locked(&self.again);
            if again.is_none() {
                return false;
            }
            if !self.lib.get().is_some_and(|l| up(l.as_ref())) {
                return true;
            }
            again.take()
        };
        let Some(f) = f else { return false };
        self.hold_with(|reached| {
            if reached {
                f();
                eprintln!("recorderd: 3a: frames again: the picture settings are set");
            } else {
                locked(&self.again).get_or_insert(f);
            }
            !reached
        })
    }

    /// The pacer's thread, until the front is stopped.
    fn pace(&self, start: u32) {
        let Some(lib) = self.lib.get() else { return };
        while self.start.load(Ordering::SeqCst) == start {
            match self.look(lib.now_us()) {
                None => std::thread::park(),
                Some(t) => {
                    let us = t.saturating_sub(lib.now_us());
                    std::thread::park_timeout(Duration::from_micros(us));
                }
            }
        }
    }

    fn wake(&self) {
        if let Some(t) = &*locked(&self.pacer) {
            t.unpark();
        }
    }

    /// Waits until both algorithms are initialised, at most [`HOLD_US`]. `false`: they are not.
    fn settle(&self) -> bool {
        let Some(lib) = self.lib.get() else {
            return true;
        };
        let end = lib.now_us().saturating_add(HOLD_US);
        while !up(lib.as_ref()) {
            if lib.now_us() >= end {
                return false;
            }
            lib.sleep_us(2_000);
        }
        true
    }

    /// Runs `f` with both algorithms in use and initialised: they answer for exposure and
    /// white balance, and what is set while they are not is lost to them. Nothing is parked
    /// until it returns. Without our slots it only calls `f`. What sets the picture while
    /// recording goes through [`Pace3a::set`].
    pub fn hold<R>(&self, f: impl FnOnce() -> R) -> R {
        self.hold_with(|_| f())
    }

    /// [`Pace3a::hold`] for `f`, which sets the whole picture through the MI ISP functions. If
    /// no frame comes to initialise the algorithms in time, `f` runs all the same, and `again`
    /// once more on the pacer's thread when they are; it replaces one that still waits. A stop
    /// of the front drops it: every start sets the picture itself.
    pub fn set<R>(&self, f: impl FnOnce() -> R, again: impl FnOnce() + Send + 'static) -> R {
        self.hold_with(|reached| {
            let r = f();
            let late = (!reached).then(|| Box::new(again) as Again);
            let waited = std::mem::replace(&mut *locked(&self.again), late).is_some();
            if !reached {
                add(&self.late);
                if !waited {
                    eprintln!(
                        "recorderd: 3a: no frame for {} ms: the picture settings are set again \
                         when frames come",
                        HOLD_US / 1000
                    );
                }
            }
            r
        })
    }

    /// `f` is told whether both algorithms are initialised.
    fn hold_with<R>(&self, f: impl FnOnce(bool) -> R) -> R {
        self.holding.fetch_add(1, Ordering::SeqCst);
        let _held = Held(self);
        let mut reached = true;
        if self.installed() {
            add(&self.holds);
            let mut c = locked(&self.ctl);
            if self.ours_still(&c) {
                self.full(&mut c);
            }
            drop(c);
            reached = self.settle();
        }
        f(reached)
    }

    /// Before the front's pipeline is stopped: every frame has its runs again, the pacer has
    /// ended, and an install still going on has given up. The slots stay ours; the library
    /// clears them with the channel.
    pub fn stop(&self) {
        self.start.fetch_add(1, Ordering::SeqCst);
        let (ours, thread) = {
            let mut c = locked(&self.ctl);
            let ours = self.ours_still(&c);
            if ours {
                self.full(&mut c);
                self.why.store(Why::Stopped as u8, Ordering::SeqCst);
                self.state.store(VENDOR, Ordering::SeqCst);
            }
            (ours, c.thread.take())
        };
        self.wake();
        *locked(&self.pacer) = None;
        if let Some(t) = thread {
            let _ = t.join();
        }
        *locked(&self.again) = None;
        if ours {
            // The library releases only what is initialised.
            self.settle();
        }
    }

    /// After the front's pipeline was stopped: releases what the library could not, because no
    /// frame came after the last switch. Only once the library has cleared its slots, which
    /// means its thread has ended.
    pub fn stopped(&self) {
        let Some(lib) = self.lib.get() else { return };
        if BOTH
            .iter()
            .all(|a| lib.slot(*a) == 0 && lib.status(*a) == 0)
        {
            for a in BOTH {
                // SAFETY: the library's thread has ended: nothing else uses the algorithm.
                unsafe { self.side(a).release() };
            }
        }
    }

    /// For [`Tune::on_change`]: a pacer that sleeps, or has parked a run, looks again.
    pub fn mode_changed(&self) {
        let mode = self.tune.ae() as u8;
        let new = self.seen_mode.swap(mode, Ordering::SeqCst) != mode;
        if self.installed() {
            self.wake();
        } else if new && mode != Ae::Off as u8 && self.state.load(Ordering::SeqCst) == VENDOR {
            eprintln!(
                "recorderd: 3a: ae={} waits for the next start of the front: {}",
                self.mode(),
                WHY[usize::from(self.why.load(Ordering::SeqCst)) % WHY.len()]
            );
        }
    }

    fn mode(&self) -> &'static str {
        match self.tune.ae() {
            Ae::Off => "off",
            Ae::Count => "count",
            Ae::Pace => "pace",
            Ae::Rest => "rest",
        }
    }

    /// For [`Tune::add_counters`]. The numbers are since the process started.
    pub fn counters(&self) -> Value {
        let n = |c: &AtomicU32| get(c);
        let state = ["vendor", "installing", "installed"]
            [usize::from(self.state.load(Ordering::SeqCst)) % 3];
        let mut v = json!({
            "state": state,
            "pacing": self.pacing.load(Ordering::SeqCst),
            "ae_runs": n(&self.ae_runs),
            "ae_changed": n(&self.ae_changed),
            "ae_same": n(&self.ae_same),
            "ae_skipped": n(&self.ae_skipped),
            "awb_runs": n(&self.awb_runs),
            "awb_computed": n(&self.awb_computed),
            "parks": n(&self.parks),
            "holds": n(&self.holds),
            "late": n(&self.late),
            "guard": n(&self.guard),
            "rests": n(&self.rests),
            "looks": n(&self.looks),
            "look_us": n(&self.look_us),
            "look_max_us": n(&self.look_max_us),
            "woke": {
                "light": n(&self.woke_light),
                "colour": n(&self.woke_colour),
                "blind": n(&self.woke_blind),
            },
            "mean_milli": n(&self.mean),
            "far_milli": n(&self.far),
            "far_max_milli": n(&self.far_max),
        });
        if state == "vendor" {
            v["why"] = json!(WHY[usize::from(self.why.load(Ordering::SeqCst)) % WHY.len()]);
        }
        v
    }
}

mi_group! {
    /// The functions of `libcus3a.so`.
    struct Fns {
        CUS3A_RegInterfaceEX(u32, u32, u32, *const Iface);
        CUS3A_SetAlgoAdaptor(u32, u32, u32);
        CUS3A_GetAlgoAdaptor(u32, u32);
        CUS3A_GetAlgoStatus(u32, u32);
        Sigma3AGetAeInterface(u32, *mut Iface);
        Sigma3AGetAwbInterface(u32, *mut Iface);
    }
}

mi_group! {
    /// The statistics, in `libmi_isp.so`: a copy of 256 bytes that the kernel keeps.
    struct Stats {
        MI_ISP_AE_GetHisto0HwStats(u32, *mut u16);
    }
}

/// The build id of the `libcus3a.so` this was written against.
pub const BUILD_ID: [u8; 20] = [
    0x65, 0x3f, 0x51, 0x91, 0x4a, 0xcc, 0xe7, 0xb6, 0x77, 0x56, 0xc4, 0xf5, 0x59, 0xbf, 0xf9, 0xeb,
    0x3f, 0xe3, 0x59, 0x75,
];
/// Where its build id note is in the loaded library, and the note's header.
const NOTE_AT: usize = 0xf4;
const NOTE_HEAD: [u8; 16] = *b"\x04\0\0\0\x14\0\0\0\x03\0\0\0GNU\0";
/// As much of the library's start as [`is_known`] reads: inside its first page.
const HEAD: usize = NOTE_AT + NOTE_HEAD.len() + BUILD_ID.len();

/// Whether `head`, the start of a loaded library, is that of [`BUILD_ID`].
fn is_known(head: &[u8; HEAD]) -> bool {
    head.starts_with(b"\x7fELF")
        && head[NOTE_AT..].starts_with(&NOTE_HEAD)
        && head[NOTE_AT + NOTE_HEAD.len()..] == BUILD_ID
}

/// The start of the loaded object that `addr` is in, and the object's address.
fn object_of(addr: usize) -> Option<(usize, &'static [u8; HEAD])> {
    // SAFETY: all zero is a valid Dl_info.
    let mut i: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out structure; dladdr takes any address.
    if unsafe { libc::dladdr(addr as *const c_void, &mut i) } == 0 || i.dli_fbase.is_null() {
        return None;
    }
    // SAFETY: the object's first page is mapped (it holds the headers the loader used), is
    // longer than HEAD, and stays: the MI libraries are never closed.
    Some((i.dli_fbase as usize, unsafe { &*i.dli_fbase.cast() }))
}

/// The library as loaded.
struct Vendor {
    f: Fns,
    /// Without it nothing rests.
    stats: Option<Stats>,
    began: std::time::Instant,
}

/// Finds the library's functions and checks that they are those of the build this was written
/// against: its build id, read where the library is loaded (no file is opened), and each
/// function at its place in it (a preloaded tracer's would not be).
pub fn open(a: &Api) -> Result<Box<dyn Cus3a>, Why> {
    let f = Fns::resolve(a).map_err(|e| {
        eprintln!("recorderd: 3a: {e}");
        Why::Missing
    })?;
    let known = [
        (f.CUS3A_RegInterfaceEX as usize, 0x2a3d),
        (f.CUS3A_SetAlgoAdaptor as usize, 0x2bb5),
        (f.CUS3A_GetAlgoAdaptor as usize, 0x2c35),
        (f.CUS3A_GetAlgoStatus as usize, 0x2c71),
        (f.Sigma3AGetAeInterface as usize, 0x5d75),
        (f.Sigma3AGetAwbInterface as usize, 0x5ddd),
    ];
    let (base, head) = object_of(known[0].0).ok_or(Why::Identity)?;
    if !is_known(head) || known.iter().any(|(at, v)| at.wrapping_sub(base) != *v) {
        return Err(Why::Identity);
    }
    Ok(Box::new(Vendor {
        f,
        stats: Stats::resolve(a).ok(),
        began: std::time::Instant::now(),
    }))
}

/// The front's 3A channel.
const CH: u32 = 0;

// Plain calls with the signatures read in the library.
impl Cus3a for Vendor {
    fn vendor(&self, algo: Algo) -> Iface {
        let mut i = Iface {
            data: std::ptr::null_mut(),
            init: None,
            release: None,
            run: None,
            ctrl: None,
        };
        // SAFETY: fills the five words.
        unsafe {
            match algo {
                Algo::Ae => (self.f.Sigma3AGetAeInterface)(CH, &mut i),
                Algo::Awb => (self.f.Sigma3AGetAwbInterface)(CH, &mut i),
            }
        };
        i
    }

    fn register(&self, slot: u32, algo: Algo, iface: &Iface) -> i32 {
        // SAFETY: the five words are copied.
        unsafe { (self.f.CUS3A_RegInterfaceEX)(CH, slot, algo as u32, iface) }
    }

    fn select(&self, slot: u32, algo: Algo) -> i32 {
        // SAFETY: a plain call.
        unsafe { (self.f.CUS3A_SetAlgoAdaptor)(CH, slot, algo as u32) }
    }

    fn slot(&self, algo: Algo) -> i32 {
        // SAFETY: a plain call.
        unsafe { (self.f.CUS3A_GetAlgoAdaptor)(CH, algo as u32) }
    }

    fn status(&self, algo: Algo) -> i32 {
        // SAFETY: a plain call.
        unsafe { (self.f.CUS3A_GetAlgoStatus)(CH, algo as u32) }
    }

    fn now_us(&self) -> u64 {
        self.began.elapsed().as_micros() as u64
    }

    fn sleep_us(&self, us: u64) {
        std::thread::sleep(Duration::from_micros(us));
    }

    fn brightness(&self, classes: &mut [u16; CLASSES]) -> bool {
        let Some(s) = &self.stats else { return false };
        // SAFETY: the function writes 128 halfwords, the size it names to the kernel.
        unsafe { (s.MI_ISP_AE_GetHisto0HwStats)(CH, classes.as_mut_ptr()) == 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicI64;

    const FRAME: u64 = 33_333;

    thread_local! {
        /// The model's lock is held by this thread: a second lock would stop the camera's.
        static LOCKED: Cell<bool> = const { Cell::new(false) };
    }

    /// The vendor's algorithms, behind the library's five words. AE walks a tenth of the way
    /// to the light with each run; AWB computes in every third call.
    #[derive(Default)]
    struct Alg {
        up: [AtomicBool; 2],
        inits: [AtomicU32; 2],
        releases: [AtomicU32; 2],
        light: AtomicU32,
        shutter: AtomicU32,
        gain: AtomicU32,
        /// Added to the shutter in every other run (an algorithm that never rests).
        hunt: AtomicU32,
        turn: AtomicU32,
        awb_calls: AtomicU32,
        /// Added to AWB's gains.
        tint: AtomicU32,
        /// The exposure compensation set; an init forgets it.
        ev: AtomicU32,
        /// The library was started anew over an algorithm nobody released: a leak, no more.
        leaky: AtomicBool,
    }

    unsafe fn alg<'a>(d: *mut c_void) -> &'a Alg {
        unsafe { &*d.cast::<Alg>() }
    }

    fn started(a: &Alg, i: usize) -> i32 {
        let up = a.up[i].swap(true, Ordering::SeqCst);
        assert!(!up || a.leaky.load(Ordering::SeqCst), "initialised twice");
        add(&a.inits[i]);
        0
    }

    fn ended(a: &Alg, i: usize) {
        let up = a.up[i].swap(false, Ordering::SeqCst);
        assert!(up || a.leaky.load(Ordering::SeqCst), "released twice");
        add(&a.releases[i]);
    }

    unsafe extern "C" fn v_ae_init(d: *mut c_void, _: *mut c_void) -> i32 {
        let a = unsafe { alg(d) };
        a.ev.store(0, Ordering::SeqCst);
        started(a, 0)
    }
    unsafe extern "C" fn v_awb_init(d: *mut c_void, _: *mut c_void) -> i32 {
        started(unsafe { alg(d) }, 1)
    }
    unsafe extern "C" fn v_ae_release(d: *mut c_void) {
        ended(unsafe { alg(d) }, 0);
    }
    unsafe extern "C" fn v_awb_release(d: *mut c_void) {
        ended(unsafe { alg(d) }, 1);
    }
    unsafe extern "C" fn v_ae_run(d: *mut c_void, _: *const c_void, r: *mut u32) {
        let a = unsafe { alg(d) };
        assert!(a.up[0].load(Ordering::SeqCst), "run without init");
        let (light, s) = (get(&a.light), get(&a.shutter));
        let step = light.abs_diff(s).div_ceil(10);
        let s = if light > s { s + step } else { s - step };
        a.shutter.store(s, Ordering::SeqCst);
        a.turn.fetch_add(1, Ordering::SeqCst);
        let s = s + (get(&a.turn) % 2) * get(&a.hunt);
        let words = [0x3c, 1, s, get(&a.gain), 1024, 0, 0, 0];
        for (i, w) in words.into_iter().enumerate() {
            unsafe { *r.add(i) = w };
        }
    }
    unsafe extern "C" fn v_awb_run(d: *mut c_void, _: *const c_void, r: *mut u32) {
        let a = unsafe { alg(d) };
        assert!(a.up[1].load(Ordering::SeqCst), "run without init");
        let computes = a.awb_calls.fetch_add(1, Ordering::SeqCst).is_multiple_of(3);
        unsafe {
            *r = 0x18;
            *r.add(1) = u32::from(computes);
            for i in 2..5 {
                *r.add(i) = 1024 + get(&a.tint);
            }
        }
    }
    unsafe extern "C" fn v_ctrl(d: *mut c_void, _: u32, param: *mut c_void) -> i32 {
        unsafe { alg(d).ev.store(*param.cast::<u32>(), Ordering::SeqCst) };
        0
    }

    /// What one frame did.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    struct Frame {
        /// The AE result the sensor got: Change and shutter.
        ae: Option<(u32, u32)>,
        /// The AWB run's Change.
        awb: Option<u32>,
    }

    #[derive(Default)]
    struct Chan {
        slot: [u8; 2],
        status: [i32; 2],
        iface: [[Option<Iface>; 2]; 2],
        frames: Vec<Frame>,
    }

    /// The library: one lock, two slots per algorithm, one step per frame, in virtual time.
    struct Lib {
        alg: &'static Alg,
        chan: Mutex<Chan>,
        now: AtomicU64,
        next: AtomicU64,
        /// Frames come.
        live: AtomicBool,
        /// The AE statistics fail: initialised, but not run.
        no_stats: AtomicBool,
        /// Where in the classes the picture's middle lies, in tenths, at the exposure 10,000
        /// for the light 10,000 (0: the histogram cannot be read), and how many hundredths of
        /// the picture are lamps, 80 classes above it.
        level: AtomicU32,
        lamps: AtomicU32,
        /// The statistics stand still.
        frozen: AtomicBool,
        /// Calls that lock until some fail (far below 0: none does), and how many then do.
        fail_in: AtomicI64,
        fails: AtomicI64,
    }

    impl Lib {
        fn new() -> Arc<Self> {
            let alg: &'static Alg = Box::leak(Box::default());
            alg.light.store(10_000, Ordering::SeqCst);
            alg.shutter.store(10_000, Ordering::SeqCst);
            alg.gain.store(2048, Ordering::SeqCst);
            let l = Arc::new(Self {
                alg,
                chan: Mutex::default(),
                now: AtomicU64::new(1_000_000),
                next: AtomicU64::new(1_000_000 + FRAME),
                live: AtomicBool::new(true),
                no_stats: AtomicBool::new(false),
                level: AtomicU32::new(300),
                lamps: AtomicU32::new(0),
                frozen: AtomicBool::new(false),
                fail_in: AtomicI64::new(-1_000),
                fails: AtomicI64::new(1),
            });
            l.create();
            l
        }

        fn locked<R>(&self, f: impl FnOnce(&mut Chan) -> R) -> R {
            assert!(!LOCKED.get(), "the library's lock is taken in a callback");
            let mut c = self.chan.lock().unwrap();
            LOCKED.set(true);
            let r = f(&mut c);
            LOCKED.set(false);
            r
        }

        /// The VPE channel is created: the vendor's functions in slot 0.
        fn create(&self) {
            self.locked(|c| {
                let frames = std::mem::take(&mut c.frames);
                *c = Chan {
                    frames,
                    ..Chan::default()
                };
                for a in BOTH {
                    c.iface[a as usize][0] = Some(vendor_iface(self.alg, a));
                }
            });
        }

        /// The VPE channel is destroyed: release, then everything is cleared.
        fn destroy(&self) {
            self.locked(|c| {
                BOTH.iter().for_each(|a| released(c, *a as usize));
                let frames = std::mem::take(&mut c.frames);
                *c = Chan {
                    frames,
                    ..Chan::default()
                };
            });
        }

        fn frame(&self) {
            let mut done = Frame::default();
            let mut r = [0u32; 15];
            self.locked(|c| {
                let Some(i) = c.iface[0][usize::from(c.slot[0])] else {
                    return;
                };
                initialised(c, 0, &i);
                if let Some(run) = i.run
                    && c.status[0] == 1
                    && !self.no_stats.load(Ordering::SeqCst)
                {
                    unsafe { run(i.data, std::ptr::null(), r.as_mut_ptr()) };
                    done.ae = Some((r[1], r[2]));
                }
            });
            self.locked(|c| {
                let Some(i) = c.iface[1][usize::from(c.slot[1])] else {
                    return;
                };
                if let Some(run) = i.run {
                    initialised(c, 1, &i);
                    unsafe { run(i.data, std::ptr::null(), r.as_mut_ptr()) };
                    done.awb = Some(r[1]);
                }
                c.frames.push(done);
            });
        }

        /// Time passes, frames come.
        fn run_to(&self, t: u64) {
            loop {
                let next = self.next.load(Ordering::SeqCst);
                if next > t {
                    break;
                }
                self.now.store(next, Ordering::SeqCst);
                if self.live.load(Ordering::SeqCst) {
                    self.frame();
                }
                self.next.store(next + FRAME, Ordering::SeqCst);
            }
            self.now.store(t, Ordering::SeqCst);
        }

        /// `MI_ISP_AE_SetEVComp`: whether the algorithm got it.
        fn set_ev(&self, mut ev: u32) -> bool {
            self.locked(|c| {
                let i = c.iface[0][usize::from(c.slot[0])];
                match i.and_then(|i| Some((i.data, i.ctrl?))) {
                    Some((d, ctrl)) if c.status[0] == 1 => {
                        unsafe { ctrl(d, 7, (&raw mut ev).cast()) };
                        self.alg.up[0].load(Ordering::SeqCst)
                    }
                    _ => false,
                }
            })
        }

        fn refuses(&self) -> bool {
            let left = self.fail_in.fetch_sub(1, Ordering::SeqCst);
            left <= 0 && left > -self.fails.load(Ordering::SeqCst)
        }

        fn frames(&self) -> Vec<Frame> {
            self.chan.lock().unwrap().frames.clone()
        }
    }

    fn vendor_iface(alg: &'static Alg, a: Algo) -> Iface {
        let ae = a == Algo::Ae;
        Iface {
            data: std::ptr::from_ref(alg).cast_mut().cast(),
            init: Some(if ae { v_ae_init } else { v_awb_init }),
            release: Some(if ae { v_ae_release } else { v_awb_release }),
            run: Some(if ae { v_ae_run } else { v_awb_run }),
            ctrl: Some(v_ctrl),
        }
    }

    fn initialised(c: &mut Chan, a: usize, i: &Iface) {
        if c.status[a] == 0
            && let Some(init) = i.init
        {
            unsafe { init(i.data, std::ptr::null_mut()) };
            c.status[a] = 1;
        }
    }

    fn released(c: &mut Chan, a: usize) {
        if c.status[a] != 0
            && let Some(i) = c.iface[a][usize::from(c.slot[a])]
            && let Some(release) = i.release
        {
            unsafe { release(i.data) };
            c.status[a] = 0;
        }
    }

    impl Cus3a for Arc<Lib> {
        fn vendor(&self, algo: Algo) -> Iface {
            vendor_iface(self.alg, algo)
        }
        fn register(&self, slot: u32, algo: Algo, iface: &Iface) -> i32 {
            if self.refuses() {
                return -1;
            }
            self.locked(|c| {
                if u32::from(c.slot[algo as usize]) == slot {
                    released(c, algo as usize);
                }
                c.iface[algo as usize][slot as usize] = Some(*iface);
            });
            0
        }
        fn select(&self, slot: u32, algo: Algo) -> i32 {
            if self.refuses() {
                return -1;
            }
            self.locked(|c| {
                if u32::from(c.slot[algo as usize]) != slot {
                    released(c, algo as usize);
                    c.status[algo as usize] = 0;
                    c.slot[algo as usize] = slot as u8;
                }
            });
            0
        }
        fn slot(&self, algo: Algo) -> i32 {
            i32::from(self.chan.lock().unwrap().slot[algo as usize])
        }
        fn status(&self, algo: Algo) -> i32 {
            self.chan.lock().unwrap().status[algo as usize]
        }
        fn now_us(&self) -> u64 {
            self.now.load(Ordering::SeqCst)
        }
        fn sleep_us(&self, us: u64) {
            self.run_to(self.now.load(Ordering::SeqCst) + us);
        }
        /// The light through the shutter, spread over a few classes, with the noise of a frame.
        fn brightness(&self, classes: &mut [u16; CLASSES]) -> bool {
            let level = f64::from(get(&self.level));
            let through = f64::from(get(&self.alg.light)) / f64::from(get(&self.alg.shutter));
            let frame = match self.frozen.load(Ordering::SeqCst) {
                true => 7,
                false => self.next.load(Ordering::SeqCst) / FRAME,
            };
            let mut rng = frame.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            *classes = [0; CLASSES];
            for i in 0..8_000u32 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let lamp = if i % 100 < get(&self.lamps) {
                    80.0
                } else {
                    0.0
                };
                let at = level / 10.0 * through + (rng % 100) as f64 / 10.0 - 5.0 + lamp;
                classes[at.clamp(0.0, 127.0) as usize] += 1;
            }
            level > 0.0
        }
    }

    /// The model with a [`Pace3a`] whose pacer the test steps itself, in the virtual time.
    /// Its own thread is ended first: that one sleeps by the real clock.
    struct Rig {
        lib: Arc<Lib>,
        tune: &'static Tune,
        pace: &'static Pace3a,
        wake: u64,
    }

    impl Rig {
        fn new(ae: &str) -> Self {
            let tune: &'static Tune = Box::leak(Box::default());
            tune.set(&format!("ae={ae}")).unwrap();
            Self {
                lib: Lib::new(),
                tune,
                pace: Pace3a::new(tune),
                wake: 0,
            }
        }

        /// Installs, and ends the pacer's thread: the test is the pacer.
        fn install(&mut self) {
            let lib = self.lib.clone();
            let n = self.pace.begin();
            self.pace.install(n, 30, || Ok(Box::new(lib)));
            // Not in the `if`: that would hold the lock the thread needs to end.
            let thread = locked(&self.pace.ctl).thread.take();
            if let Some(t) = thread {
                self.pace.start.fetch_add(1, Ordering::SeqCst);
                self.pace.wake();
                t.join().unwrap();
            }
            self.wake = self.lib.now_us();
        }

        fn installed(ae: &str) -> Self {
            let mut r = Self::new(ae);
            r.install();
            assert_eq!(r.pace.counters()["state"], "installed");
            r
        }

        /// Steps the pacer when it wants it, for `n` frames. Returns what they did.
        fn frames(&mut self, n: u64) -> Vec<Frame> {
            let from = self.lib.frames().len();
            let end = self.lib.now_us() + n * FRAME;
            while self.lib.now_us() < end {
                let t = self.wake.min(end);
                self.lib.run_to(t.max(self.lib.now_us()));
                if self.wake <= self.lib.now_us() {
                    let next = self.pace.look(self.lib.now_us());
                    self.wake = next.unwrap_or(u64::MAX);
                    assert!(self.wake > self.lib.now_us(), "a pacer that does not sleep");
                }
            }
            self.lib.frames()[from..].to_vec()
        }

        /// As an unpark does.
        fn poke(&mut self) {
            self.wake = self.lib.now_us();
        }

        fn n(&self, key: &str) -> u64 {
            self.pace.counters()[key].as_u64().unwrap()
        }

        fn calls(&self) -> [[u32; 2]; 2] {
            let a = self.lib.alg;
            [0, 1].map(|i| [get(&a.inits[i]), get(&a.releases[i])])
        }
    }

    fn runs(f: &[Frame]) -> usize {
        f.iter().filter(|f| f.ae.is_some()).count()
    }

    fn awb(f: &[Frame]) -> usize {
        f.iter().filter(|f| f.awb.is_some()).count()
    }

    /// `ae=off` at the start: nothing is looked up in the library, and nothing is installed.
    #[test]
    fn off_touches_nothing() {
        let r = Rig::new("off");
        let n = r.pace.begin();
        r.pace.install(n, 30, || panic!("looked up"));
        assert!(r.pace.lib.get().is_none());
        assert_eq!(r.pace.hold(|| 5), 5);
        r.pace.stop();
        r.pace.stopped();
        assert_eq!(r.pace.step(0), None);
        let c = r.pace.counters();
        assert_eq!((&c["state"], &c["why"]), (&json!("vendor"), &json!(WHY[0])));
        // A switch while recording waits for the next start.
        r.tune.set("ae=count").unwrap();
        r.pace.mode_changed();
        assert_eq!(r.pace.counters()["state"], "vendor");
        assert!(r.pace.wanted());
    }

    /// Installed, every frame has the vendor's own runs and results; `off` and `count` change
    /// nothing. The vendor's algorithm was released once and started once.
    #[test]
    fn installed_the_vendor_runs_behind_ours() {
        let mut r = Rig::installed("count");
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
        for mode in ["count", "off"] {
            r.tune.set(&format!("ae={mode}")).unwrap();
            r.poke();
            let (ae, w) = (r.n("ae_runs"), r.n("awb_runs"));
            let f = r.frames(60);
            assert_eq!((runs(&f), awb(&f)), (60, 60), "{mode}");
            assert!(f.iter().all(|f| f.ae == Some((1, 10_000))));
            assert_eq!(f.iter().filter(|f| f.awb == Some(1)).count(), 20);
            assert_eq!((r.n("ae_runs") - ae, r.n("awb_runs") - w), (60, 60));
            assert_eq!(r.wake, u64::MAX, "the pacer sleeps");
        }
        assert_eq!(r.n("ae_same") + 1, r.n("ae_changed"));
        assert_eq!((r.n("parks"), r.n("looks")), (0, 0));
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
    }

    /// Whichever call fails, the vendor's own slot runs again and nothing of ours is in use.
    #[test]
    fn an_install_that_fails_leaves_the_vendor() {
        // The two registers of slot 1, then those of slot 0.
        for step in 0..4 {
            let mut r = Rig::new("pace");
            r.lib.fail_in.store(step, Ordering::SeqCst);
            r.install();
            assert_eq!(r.pace.counters()["why"], WHY[Why::Refused as usize]);
            let f = r.frames(30);
            assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0], "step {step}");
            assert_eq!((runs(&f), awb(&f)), (30, 30), "step {step}");
            let n = r.n("ae_runs");
            r.frames(10);
            assert_eq!(r.n("ae_runs"), n, "step {step}: still ours");
            // Started as often as released, but for the one in use.
            for [i, rel] in r.calls() {
                assert_eq!(i, rel + 1, "step {step}");
            }
            assert!(r.pace.hold(|| r.lib.set_ev(3)));
        }
        // The library cannot be used at all.
        for why in [Why::Missing, Why::Identity] {
            let r = Rig::new("pace");
            let n = r.pace.begin();
            r.pace.install(n, 30, || Err(why));
            assert_eq!(r.pace.counters()["why"], WHY[why as usize]);
            assert_eq!(r.calls(), [[0, 0], [0, 0]]);
        }
    }

    /// No frames, before the install or in the middle of it: it gives up in bounded time.
    #[test]
    fn an_install_without_frames_gives_up() {
        let mut r = Rig::new("pace");
        r.lib.live.store(false, Ordering::SeqCst);
        let t = r.lib.now_us();
        r.install();
        assert_eq!(r.pace.counters()["why"], WHY[Why::Timeout as usize]);
        assert!(r.lib.now_us() - t <= INSTALL_US + 10_000);
        assert_eq!(r.calls(), [[0, 0], [0, 0]]);
        // The statistics fail: initialised, never run.
        let mut r = Rig::new("pace");
        r.lib.no_stats.store(true, Ordering::SeqCst);
        r.install();
        assert_eq!(r.pace.counters()["why"], WHY[Why::Timeout as usize]);
        assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
        r.lib.no_stats.store(false, Ordering::SeqCst);
        assert_eq!(runs(&r.frames(10)), 10);
        // Another start tries again.
        r.pace.stop();
        r.lib.destroy();
        r.pace.stopped();
        r.lib.create();
        r.install();
        assert_eq!(r.pace.counters()["state"], "installed");
    }

    /// An install of an earlier start, or one the front's stop ends, does nothing more.
    #[test]
    fn a_stop_ends_an_install() {
        let r = Rig::new("pace");
        let n = r.pace.begin();
        r.pace.stop();
        r.pace.install(n, 30, || panic!("looked up"));
        // In the middle: the thread waits for frames that do not come.
        r.lib.live.store(false, Ordering::SeqCst);
        let n = r.pace.begin();
        std::thread::scope(|s| {
            let lib = r.lib.clone();
            s.spawn(|| r.pace.install(n, 30, move || Ok(Box::new(Slow(lib)))));
            while r.pace.lib.get().is_none() {
                std::thread::yield_now();
            }
            r.pace.stop();
        });
        assert_eq!(r.pace.counters()["why"], WHY[Why::Stopped as usize]);
        r.lib.destroy();
        r.pace.stopped();
        assert_eq!(r.calls(), [[0, 0], [0, 0]]);
    }

    /// The model with a clock that stands still, so that only a stop ends a wait.
    struct Slow(Arc<Lib>);

    impl Cus3a for Slow {
        fn vendor(&self, algo: Algo) -> Iface {
            self.0.vendor(algo)
        }
        fn register(&self, slot: u32, algo: Algo, iface: &Iface) -> i32 {
            self.0.register(slot, algo, iface)
        }
        fn select(&self, slot: u32, algo: Algo) -> i32 {
            self.0.select(slot, algo)
        }
        fn slot(&self, algo: Algo) -> i32 {
            self.0.slot(algo)
        }
        fn status(&self, algo: Algo) -> i32 {
            self.0.status(algo)
        }
        fn now_us(&self) -> u64 {
            0
        }
        fn sleep_us(&self, _: u64) {
            std::thread::yield_now();
        }
        fn brightness(&self, classes: &mut [u16; CLASSES]) -> bool {
            self.0.brightness(classes)
        }
    }

    fn woke(r: &Rig, why: &str) -> u64 {
        r.pace.counters()["woke"][why].as_u64().unwrap()
    }

    /// `rest`, steady light: first as `pace`, after two seconds one run of each in three, with
    /// a look at the brightness in every third frame. The noise of a frame wakes nothing.
    #[test]
    fn rest_leaves_nearly_all_runs_out() {
        let mut r = Rig::installed("rest");
        r.frames(40);
        assert_eq!((r.n("rests"), r.n("looks")), (0, 0));
        r.frames(80);
        assert_eq!(r.n("rests"), 1);
        let (looks, skipped) = (r.n("looks"), r.n("ae_skipped"));
        let f = r.frames(1800);
        assert!((19..=21).contains(&runs(&f)), "{}", runs(&f));
        assert!((19..=21).contains(&awb(&f)), "{}", awb(&f));
        assert!(f.iter().all(|f| f.awb != Some(0)), "each AWB run computes");
        assert!((520..=620).contains(&(r.n("looks") - looks)));
        assert!((1775..=1785).contains(&(r.n("ae_skipped") - skipped)));
        assert_eq!((r.n("rests"), r.n("guard")), (1, 0));
        assert_eq!(["light", "colour", "blind"].map(|w| woke(&r, w)), [0; 3]);
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
        // The mean of the model's picture is class 30, less half a class.
        assert!((29_000..=30_500).contains(&r.n("mean_milli")));
        // Another mode ends it.
        r.tune.set("ae=pace").unwrap();
        r.poke();
        assert_eq!(runs(&r.frames(60)), 20);
    }

    /// The light changes at any phase of a rest: an AE run sees it as soon as with `pace`, and
    /// from then on every frame has its runs until the exposure is steady.
    #[test]
    fn rest_follows_a_change_as_soon_as_pace_does() {
        for i in 0..40 {
            for light in [30_000, 10_800, 9_200, 3_000] {
                let mut r = Rig::installed("rest");
                r.frames(150 + i);
                assert_eq!(r.n("rests"), 1);
                let seen = r.n("ae_runs");
                r.lib.alg.light.store(light, Ordering::SeqCst);
                let f = r.frames(90);
                let first = f.iter().position(|f| f.ae.is_some()).unwrap();
                assert!(first <= 3, "{light}: {first} frames, {} runs", seen);
                // Few steps to a small change: fewer runs in a row.
                let n = if light.abs_diff(10_000) > 1_000 {
                    40
                } else {
                    15
                };
                assert!(
                    f[first..first + n].iter().all(|f| f.ae.is_some()),
                    "{light}"
                );
                r.frames(300);
                assert_eq!(r.lib.alg.shutter.load(Ordering::SeqCst), light);
                assert!(runs(&r.frames(90)) <= 4, "{light}: at rest again");
                assert_eq!(r.calls(), [[2, 1], [2, 1]]);
            }
        }
    }

    /// Lamps in a small part of the picture, a change the mean hides and one while the picture
    /// is dark: each ends the rest. If the exposure stays, it is paced and rests again.
    #[test]
    fn rest_sees_a_change_in_a_part_of_the_picture() {
        let mut r = Rig::installed("rest");
        r.frames(150);
        r.lib.lamps.store(3, Ordering::SeqCst);
        let f = r.frames(6);
        assert!(runs(&f) >= 1 && woke(&r, "light") == 1, "{f:?}");
        assert!(runs(&r.frames(45)) >= 14, "paced");
        r.frames(60);
        assert_eq!((r.n("rests"), runs(&r.frames(180))), (2, 2));
        // The lamps go and the rest gets as much brighter.
        r.lib.lamps.store(0, Ordering::SeqCst);
        r.lib.level.store(324, Ordering::SeqCst);
        r.frames(6);
        assert_eq!(woke(&r, "light"), 2);
        // Night: the middle in class 6, then in class 7.
        r.lib.level.store(60, Ordering::SeqCst);
        r.frames(200);
        let n = woke(&r, "light");
        r.frames(300);
        assert_eq!(woke(&r, "light"), n, "noise in the dark");
        r.lib.level.store(70, Ordering::SeqCst);
        r.frames(6);
        assert_eq!(woke(&r, "light"), n + 1);
    }

    /// Light that keeps changing without the exposure following is never worse than `pace`.
    #[test]
    fn a_restless_picture_costs_no_more_runs_than_pace() {
        let mut r = Rig::installed("rest");
        r.frames(100);
        let mut n = 0;
        for i in 0..150 {
            r.lib.level.store(300 + i % 2 * 40, Ordering::SeqCst);
            n += runs(&r.frames(6));
        }
        assert!(n <= 305, "{n} runs in 900 frames");
        assert!(woke(&r, "light") >= 5);
    }

    /// Slow drifts add up: of the light and of AWB's gains.
    #[test]
    fn a_rest_does_not_follow_a_drift() {
        let mut r = Rig::installed("rest");
        r.frames(150);
        for i in 0..40 {
            r.lib.level.store(300 + i, Ordering::SeqCst);
            r.frames(12);
        }
        assert!(
            (2..=5).contains(&woke(&r, "light")),
            "{}",
            woke(&r, "light")
        );
        r.frames(150);
        for _ in 0..20 {
            r.lib.alg.tint.fetch_add(3, Ordering::SeqCst);
            r.frames(30);
        }
        assert!(
            (2..=5).contains(&woke(&r, "colour")),
            "{}",
            woke(&r, "colour")
        );
    }

    /// Statistics that stand still or cannot be read: no rest for a minute, `pace` instead.
    #[test]
    fn without_statistics_it_paces() {
        let mut r = Rig::installed("rest");
        r.lib.level.store(0, Ordering::SeqCst);
        r.frames(200);
        assert_eq!((r.n("rests"), r.n("looks")), (0, 1));
        assert_eq!(runs(&r.frames(90)), 30);
        let mut r = Rig::installed("rest");
        r.lib.frozen.store(true, Ordering::SeqCst);
        r.frames(200);
        assert_eq!((r.n("rests"), woke(&r, "blind")), (1, 1));
        assert_eq!(runs(&r.frames(90)), 30);
        r.lib.frozen.store(false, Ordering::SeqCst);
        r.frames(1800);
        assert_eq!(r.n("rests"), 2);
        assert!(runs(&r.frames(90)) <= 4);
        // A setting ends a rest, and is followed by every frame's runs.
        r.pace.hold(|| ());
        r.poke();
        assert_eq!(runs(&r.frames(12)), 12);
    }

    /// Steady light: AE in every third frame, AWB in every sixth, each AWB run computed, the
    /// algorithms never started anew. All of it by the frames, not by the pacer's say.
    #[test]
    fn pace_leaves_runs_out_in_steady_light() {
        let mut r = Rig::installed("pace");
        let f = r.frames(40);
        assert!(runs(&f[..12]) == 12, "steady is not known yet: {f:?}");
        let (skipped, wakes) = (r.n("ae_skipped"), r.n("parks"));
        let f = r.frames(180);
        assert_eq!(runs(&f), 60, "{f:?}");
        assert_eq!(awb(&f), 30);
        assert!(
            f.iter().all(|f| f.awb != Some(0)),
            "an AWB run without a result"
        );
        for w in f.windows(3) {
            assert_eq!(runs(w), 1, "evenly: {f:?}");
        }
        assert_eq!(r.n("ae_skipped") - skipped, 120);
        assert_eq!(r.n("parks") - wakes, 60);
        assert_eq!(r.pace.counters()["pacing"], true);
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
        assert_eq!(r.n("guard"), 0);
    }

    /// The light changes: from the first run that sees it on, every frame has its runs, until
    /// the exposure has been steady for 15 of them.
    #[test]
    fn pace_follows_a_change_at_once() {
        let mut r = Rig::installed("pace");
        r.frames(100);
        assert_eq!(r.pace.counters()["pacing"], true);
        r.lib.alg.light.store(30_000, Ordering::SeqCst);
        let f = r.frames(60);
        let first = f.iter().position(|f| f.ae.is_some()).unwrap();
        assert!(first < 3);
        assert!(f[first..first + 45].iter().all(|f| f.ae.is_some()), "{f:?}");
        assert!(
            f[first + 1..first + 45].iter().all(|f| f.awb.is_some()),
            "{f:?}"
        );
        // The walk to the new light is the vendor's, run for run.
        let mut s = 10_000u32;
        for f in &f[first..first + 45] {
            s += (30_000 - s).div_ceil(10);
            assert_eq!(f.ae, Some((1, s)));
        }
        let f = r.frames(200);
        assert!(runs(&f) < 90, "steady again: {}", runs(&f));
        assert_eq!(r.lib.alg.shutter.load(Ordering::SeqCst), 30_000);
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
    }

    /// A slow drift, each step under 2 %, is a change once it adds up.
    #[test]
    fn a_drift_adds_up() {
        let mut r = Rig::installed("pace");
        r.frames(100);
        let mut full = 0;
        for _ in 0..40 {
            r.lib.alg.light.fetch_add(100, Ordering::SeqCst);
            full += usize::from(runs(&r.frames(12)) == 12);
        }
        assert!(full >= 10, "{full}");
        assert!(r.pace.reference.load(Ordering::Relaxed) > 10_300 * 2048 * 1024);
    }

    /// No run is left out right after new values: the kernel sends them to the sensor with the
    /// next two. An algorithm that never rests is never paced.
    #[test]
    fn new_values_get_two_more_runs() {
        let mut r = Rig::installed("pace");
        r.frames(100);
        // One small step, under 2 %.
        r.lib.alg.light.fetch_add(100, Ordering::SeqCst);
        r.lib.alg.shutter.fetch_add(99, Ordering::SeqCst);
        let f = r.frames(60);
        let new = f
            .iter()
            .position(|f| f.ae.is_some_and(|(_, s)| s == 10_100))
            .unwrap();
        assert!(f[new..new + 3].iter().all(|f| f.ae.is_some()), "{f:?}");
        assert!(runs(&f) < 26, "and then paced again: {f:?}");
        r.lib.alg.hunt.store(1, Ordering::SeqCst);
        r.frames(12);
        let f = r.frames(60);
        assert_eq!((runs(&f), awb(&f)), (60, 60));
    }

    /// Settings made while paced reach the algorithm, whatever the pacer is doing; without a
    /// hold a parked run's do not. Pacing goes on afterwards.
    #[test]
    fn a_hold_reaches_the_algorithm() {
        let mut r = Rig::installed("pace");
        r.frames(100);
        for i in 0..12 {
            // Every phase of the pacer.
            r.frames(30 + i % 3);
            r.lib.run_to(r.lib.now_us() + i * 5_000);
            r.lib.alg.ev.store(0, Ordering::SeqCst);
            let n = r.n("holds");
            let held = r.pace.hold(|| {
                assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
                // Nested, and the pacer looks meanwhile.
                assert_eq!(r.pace.step(r.lib.now_us()), None);
                let ok = r.pace.hold(|| r.lib.set_ev(3));
                r.lib.run_to(r.lib.now_us() + 700_000);
                assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
                ok
            });
            assert!(held, "round {i}");
            assert_eq!(get(&r.lib.alg.ev), 3, "round {i}");
            assert_eq!(r.n("holds"), n + 2);
            r.poke();
        }
        r.frames(40);
        assert_eq!(r.pace.counters()["pacing"], true);
        assert_eq!(get(&r.lib.alg.ev), 3, "a switch does not lose it");
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
        // What the hold is for: right after a switch the library has no algorithm to ask.
        while r.lib.status(Algo::Ae) == 1 {
            r.lib.run_to(r.wake);
            r.wake = r.pace.step(r.lib.now_us()).unwrap();
        }
        assert!(!r.lib.set_ev(5));
    }

    /// The frames stop at any phase of the pacer, for longer than a hold waits, and a setting
    /// is made meanwhile: the algorithm has it once frames come, and pacing goes on.
    #[test]
    fn a_setting_without_frames_is_made_again() {
        let mut lost = 0;
        for i in 0..24 {
            let mut r = Rig::installed("pace");
            r.frames(100);
            let end = r.lib.now_us() + i * 8_000;
            while r.wake <= end {
                r.lib.run_to(r.wake);
                r.wake = r.pace.look(r.lib.now_us()).unwrap();
            }
            r.lib.run_to(end);
            r.lib.live.store(false, Ordering::SeqCst);
            let set = |ev: u32| {
                let l = r.lib.clone();
                r.pace
                    .set(|| r.lib.set_ev(ev), move || assert!(l.set_ev(ev)))
            };
            // The last one counts.
            let reached = [3, 4].map(set);
            lost += reached.iter().filter(|r| !**r).count();
            // Also when only AWB was not initialised.
            let late = r.n("late");
            assert!(late == 2 || (late == 0 && reached == [true; 2]), "{i}");
            r.poke();
            r.frames(30);
            assert_eq!(locked(&r.pace.again).is_some(), late > 0, "{i}");
            r.lib.live.store(true, Ordering::SeqCst);
            r.frames(3);
            assert_eq!(get(&r.lib.alg.ev), 4, "{i}");
            assert!(locked(&r.pace.again).is_none());
            r.frames(40);
            assert_eq!(r.pace.counters()["pacing"], true, "{i}");
            assert_eq!((r.n("late"), r.n("guard")), (late, 0));
            assert_eq!(r.calls(), [[2, 1], [2, 1]]);
        }
        assert!(lost >= 12, "the stall hit no parked run: {lost}");
    }

    /// Stopped with a run parked, and a setting made that waits.
    fn waiting(r: &Rig, ev: u32) {
        r.lib.live.store(false, Ordering::SeqCst);
        assert!(r.pace.switch(&mut locked(&r.pace.ctl), Algo::Ae, false));
        let l = r.lib.clone();
        let again = move || assert!(l.set_ev(ev));
        assert!(!r.pace.set(|| r.lib.set_ev(ev), again));
        assert_eq!(r.n("late"), 1);
    }

    /// A setting that waits is dropped by a stop of the front (each start sets the picture)
    /// and by a later one that arrived; `ae` set to `count` meanwhile does not lose it.
    #[test]
    fn a_waiting_setting_ends() {
        let mut r = Rig::installed("pace");
        waiting(&r, 3);
        r.pace.stop();
        assert!(locked(&r.pace.again).is_none());

        r = Rig::installed("pace");
        waiting(&r, 3);
        r.lib.live.store(true, Ordering::SeqCst);
        assert!(r.pace.set(|| r.lib.set_ev(5), || panic!("it arrived")));
        r.poke();
        r.frames(5);
        assert_eq!(get(&r.lib.alg.ev), 5);

        r = Rig::installed("pace");
        waiting(&r, 3);
        r.tune.set("ae=count").unwrap();
        r.poke();
        r.frames(5);
        r.lib.live.store(true, Ordering::SeqCst);
        r.frames(3);
        assert_eq!(get(&r.lib.alg.ev), 3);
        assert_eq!(r.wake, u64::MAX, "the pacer sleeps again");
    }

    /// The real pacer thread sets it.
    #[test]
    fn the_pacer_thread_sets_what_waits() {
        let r = Rig::new("pace");
        let lib = r.lib.clone();
        let n = r.pace.begin();
        r.pace.install(n, 30, || Ok(Box::new(lib)));
        waiting(&r, 3);
        r.lib.live.store(true, Ordering::SeqCst);
        for _ in 0..5_000 {
            if get(&r.lib.alg.ev) == 3 {
                break;
            }
            r.lib.run_to(r.lib.now_us() + FRAME / 2);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(get(&r.lib.alg.ev), 3);
        r.pace.stop();
    }

    /// The start: the hold is there before the slots, so nothing is parked before the IQ file
    /// and the settings are in, however late they come.
    #[test]
    fn nothing_is_parked_before_the_first_settings() {
        let mut r = Rig::new("pace");
        let pace = r.pace;
        pace.hold(|| {
            r.install();
            assert_eq!(runs(&r.frames(60)), 60);
            r.lib.live.store(false, Ordering::SeqCst);
            r.frames(30);
            assert!(r.lib.set_ev(3));
        });
        assert_eq!(get(&r.lib.alg.ev), 3);
        assert_eq!(r.n("parks"), 0);
    }

    /// `ae` set while recording, both ways, in one start.
    #[test]
    fn the_mode_changes_while_recording() {
        let mut r = Rig::installed("count");
        r.frames(60);
        for _ in 0..3 {
            r.tune.set("ae=pace").unwrap();
            r.pace.mode_changed();
            r.poke();
            r.frames(6);
            assert_eq!(runs(&r.frames(60)), 20);
            r.tune.set("ae=off").unwrap();
            r.pace.mode_changed();
            r.poke();
            r.frames(1);
            assert_eq!(runs(&r.frames(60)), 60);
            assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
        }
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
    }

    /// Frames come and AE does not run after a switch back: pacing ends for this start, once.
    #[test]
    fn the_guard_ends_pacing() {
        let mut r = Rig::installed("pace");
        r.frames(100);
        r.lib.no_stats.store(true, Ordering::SeqCst);
        r.frames(30);
        assert_eq!(
            (r.n("guard"), &r.pace.counters()["pacing"]),
            (1, &json!(false))
        );
        assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
        assert_eq!(r.wake, u64::MAX);
        r.lib.no_stats.store(false, Ordering::SeqCst);
        r.poke();
        assert_eq!(runs(&r.frames(100)), 100);
        assert_eq!(r.n("guard"), 1);
        // The next start paces again.
        r.pace.stop();
        r.lib.destroy();
        r.pace.stopped();
        r.lib.create();
        r.install();
        r.frames(100);
        assert_eq!(r.pace.counters()["pacing"], true);
    }

    /// A slot the library refuses while pacing ends it too.
    #[test]
    fn a_refused_switch_ends_pacing() {
        let mut r = Rig::installed("pace");
        r.frames(100);
        while r.lib.slot(Algo::Ae) == 0 {
            r.frames(1);
        }
        // AE's way back, and the next try too.
        r.lib.fail_in.store(0, Ordering::SeqCst);
        r.lib.fails.store(2, Ordering::SeqCst);
        r.frames(20);
        assert_eq!(r.n("guard"), 1);
        assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
        assert_eq!(runs(&r.frames(60)), 60);
        assert_eq!(r.wake, u64::MAX);
    }

    /// Frames that stop, whatever the pacer had parked, are not the guard's business.
    #[test]
    fn a_stalled_front_is_not_the_guards() {
        for more in 0..6 {
            let mut r = Rig::installed("pace");
            r.frames(100 + more);
            r.lib.live.store(false, Ordering::SeqCst);
            r.frames(60);
            r.lib.live.store(true, Ordering::SeqCst);
            r.frames(9);
            assert_eq!(runs(&r.frames(60)), 20, "{more}");
            assert_eq!(r.n("guard"), 0);
        }
    }

    /// Front restarts at every phase, with frames and without: the vendor's algorithm is
    /// released exactly once for each time it was started, and the next start installs again.
    #[test]
    fn front_restarts_release_what_was_started() {
        let mut r = Rig::installed("pace");
        for i in 0..24u64 {
            r.frames(60 + i % 7);
            r.lib.run_to(r.lib.now_us() + (i % 4) * 9_000);
            if i % 3 == 0 {
                r.lib.live.store(false, Ordering::SeqCst);
                r.frames(3);
            }
            r.pace.stop();
            assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
            r.lib.destroy();
            r.pace.stopped();
            for [i, rel] in r.calls() {
                assert_eq!(i, rel, "leaked or released twice");
            }
            r.lib.live.store(true, Ordering::SeqCst);
            r.lib.create();
            // Also with `ae` set back meanwhile: the slots stay for the next switch.
            r.tune.set(["ae=pace", "ae=off"][(i % 2) as usize]).unwrap();
            r.install();
            assert_eq!(r.pace.counters()["state"], "installed", "{i}");
            r.tune.set("ae=pace").unwrap();
            r.poke();
        }
        r.frames(60);
        assert_eq!(r.pace.counters()["pacing"], true);
    }

    /// The library is started anew while the front runs, at every phase of the pacer: exposure
    /// goes on in every case, and a front restart puts the slots in again.
    #[test]
    fn a_library_started_anew_is_the_vendors() {
        let mut left = 0;
        for i in 0..24 {
            let mut r = Rig::installed("pace");
            r.lib.alg.leaky.store(true, Ordering::SeqCst);
            r.frames(100);
            let end = r.lib.now_us() + i * 5_000;
            while r.wake <= end {
                r.lib.run_to(r.wake);
                r.wake = r.pace.step(r.lib.now_us()).unwrap();
            }
            r.lib.run_to(end);
            r.lib.destroy();
            r.lib.create();
            if i % 2 == 0 {
                r.frames(1);
            }
            r.frames(25);
            assert!(runs(&r.frames(60)) >= 20, "{i}: exposure stands still");
            if r.pace.counters()["state"] == "vendor" {
                left += 1;
                assert_eq!(r.pace.counters()["why"], WHY[Why::Reset as usize]);
                assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
                assert_eq!(runs(&r.frames(60)), 60);
            }
            assert!(r.pace.hold(|| r.lib.set_ev(2)));
            r.pace.stop();
            r.lib.destroy();
            r.pace.stopped();
            r.lib.create();
            r.install();
            assert_eq!(r.pace.counters()["state"], "installed");
        }
        // In the others the library had not initialised the slot yet: the guard ends pacing.
        assert!(left >= 20, "{left}");
    }

    /// A front whose channel was not destroyed keeps its algorithm.
    #[test]
    fn nothing_is_released_under_a_running_library() {
        let r = Rig::installed("pace");
        r.pace.stop();
        r.pace.stopped();
        assert_eq!(r.calls(), [[2, 1], [2, 1]]);
        r.lib.destroy();
        assert_eq!(r.calls(), [[2, 2], [2, 2]]);
        r.pace.stop();
        r.pace.stopped();
        assert_eq!(r.calls(), [[2, 2], [2, 2]]);
    }

    /// The real pacer thread beside a thread of frames, holds and mode changes: nothing
    /// deadlocks, and a stop ends it.
    #[test]
    fn the_pacer_thread_starts_and_ends() {
        let r = Rig::new("pace");
        for _ in 0..3 {
            let lib = r.lib.clone();
            let n = r.pace.begin();
            r.pace.install(n, 30, || Ok(Box::new(lib)));
            assert!(locked(&r.pace.ctl).thread.is_some());
            for i in 0..400u32 {
                r.lib.run_to(r.lib.now_us() + FRAME / 2);
                if i % 50 == 0 {
                    assert!(r.pace.hold(|| r.lib.set_ev(i)));
                }
                if i == 390 {
                    // Started anew: the pacer has nothing to do, and still ends.
                    r.lib.alg.leaky.store(true, Ordering::SeqCst);
                    r.lib.destroy();
                    r.lib.create();
                }
                if i % 90 == 0 {
                    r.tune
                        .set(["ae=off", "ae=pace"][(i / 90 % 2) as usize])
                        .unwrap();
                    r.pace.mode_changed();
                }
            }
            r.pace.stop();
            assert!(locked(&r.pace.ctl).thread.is_none());
            assert_eq!(BOTH.map(|a| r.lib.slot(a)), [0, 0]);
            r.lib.destroy();
            r.pace.stopped();
            assert!(r.lib.alg.up.iter().all(|u| !u.load(Ordering::SeqCst)));
            r.lib.create();
        }
    }

    /// The library is known by the build id where it is loaded, not by its name or file.
    #[test]
    fn only_the_known_build_is_taken() {
        let mut h = [0u8; HEAD];
        assert!(!is_known(&h));
        h[..4].copy_from_slice(b"\x7fELF");
        h[NOTE_AT..NOTE_AT + 16].copy_from_slice(&NOTE_HEAD);
        h[NOTE_AT + 16..].copy_from_slice(&BUILD_ID);
        assert!(is_known(&h));
        for i in [0, NOTE_AT, NOTE_AT + 12, NOTE_AT + 16, HEAD - 1] {
            let mut other = h;
            other[i] ^= 1;
            assert!(!is_known(&other), "{i}");
        }
        // This test binary is some other object.
        let (_, head) = object_of(only_the_known_build_is_taken as fn() as usize).unwrap();
        assert!(!is_known(head));
    }

    #[test]
    fn near_is_two_percent() {
        assert!(near(1000, 1000) && near(1020, 1000) && near(980, 1000));
        assert!(!near(1021, 1000) && !near(979, 1000));
        assert!(!near(1, 0) && near(0, 0) && !near(u64::MAX, 1));
    }
}
