//! The engine in batches (`engine_batch_ms`, README "Engine in batches"): whoever waits for the
//! engine, or changes what is recorded, is answered at once and not at the end of a batch.
//!
//! The batches here last [`BATCH`], a minute in place of 100 ms, so that nothing is a matter
//! of milliseconds: an input that rings nobody stays in the queue for the whole test, and a
//! sender whose ring were missing would run into [`SOON`].

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{tempdir, wait_for};
use dtt_core::events::EventKind;
use recorderd::bell;
use recorderd::engine::{Command, Engine, Input, Push, Shared};
use recorderd::hal::sim::{SimClock, SimEncoderControl};
use recorderd::hal::{
    AccessUnit, Clock, GpsPort, MotionSample, Pmu, PmuEvent, StreamId, StreamInfo, VideoSource,
};
use recorderd::ipc::{Ctx, K_REQUEST, K_RESPONSE, Server, StillCache, read_frame, write_frame};
use recorderd::presence::{PresenceConfig, RearSignal, spawn_poller};
use recorderd::runner::{
    QUEUED_BYTES, queue, run_engine, send_now, start_media_feeds, start_sensor_feeds, start_tick,
};
use serde_json::{Value, json};

/// How long the engine lets inputs collect here.
const BATCH: Duration = Duration::from_secs(60);
/// What counts as at once: far less than a batch, far more than a busy test machine needs.
const SOON: Duration = Duration::from_secs(20);

/// The bell is the process's: one engine at a time.
static ONE: Mutex<()> = Mutex::new(());

/// An engine that runs in batches on a thread of its own, with the card writer's thread and
/// without media.
struct Batched {
    _one: std::sync::MutexGuard<'static, ()>,
    dir: PathBuf,
    tx: SyncSender<Input>,
    bus: Receiver<Push>,
    clock: Arc<SimClock>,
    shared: Arc<Shared>,
    encoder: SimEncoderControl,
    ctx: Ctx,
    stop: Arc<AtomicBool>,
    engine: Option<std::thread::JoinHandle<Engine>>,
}

impl Batched {
    fn start(tag: &str, prepare: impl FnOnce(&Path, &mut recorderd::simulation::SimSpec)) -> Self {
        Self::start_with(tag, prepare, |_| {})
    }

    fn start_with(
        tag: &str,
        prepare: impl FnOnce(&Path, &mut recorderd::simulation::SimSpec),
        set_up: impl FnOnce(&mut Engine),
    ) -> Self {
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir(tag);
        let (sd, data) = (dir.join("sd"), dir.join("data"));
        let mut spec = common::spec(2);
        spec.writer_thread = true;
        prepare(&sd, &mut spec);
        let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
        let mut engine = env.engine;
        set_up(&mut engine);
        let (tx, rx) = queue();
        let ctx = Ctx {
            tx: tx.clone(),
            bus: engine.bus.clone(),
            live: engine.live.clone(),
            stills: Arc::new(StillCache::new(
                engine.jpeg(),
                engine.clock(),
                engine.shared.clone(),
            )),
            lab_stall: None,
            lab_tune: None,
        };
        let (bus, shared) = (engine.bus.subscribe(), engine.shared.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            run_engine(&mut engine, &rx, &stopped, bell::engine(), || BATCH);
            engine
        });
        Self {
            _one: one,
            dir,
            tx,
            bus,
            clock: env.clock,
            shared,
            encoder: env.encoder,
            ctx,
            stop,
            engine: Some(thread),
        }
    }

    /// One request over the socket's own path.
    fn socket(&self) -> (PathBuf, UnixStream) {
        let path =
            std::env::temp_dir().join(format!("eb-{}.sock", &dtt_core::encoding::random_id()[..8]));
        Server::start(&path, self.ctx.clone()).unwrap();
        let s = UnixStream::connect(&path).unwrap();
        s.set_read_timeout(Some(SOON)).unwrap();
        (path, s)
    }

    /// The next push that `pick` takes.
    fn push(&self, what: &str, pick: impl Fn(&Push) -> bool) {
        let end = Instant::now() + SOON;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.bus.recv_timeout(left) {
                Ok(p) if pick(&p) => return,
                Ok(_) => {}
                Err(e) => panic!("{what}: {e}"),
            }
        }
    }

    /// Stops the engine as a stop does, and gives it back.
    fn stop(mut self) -> Engine {
        let engine = self.end();
        let _ = std::fs::remove_dir_all(&self.dir);
        engine
    }

    fn end(&mut self) -> Engine {
        self.stop.store(true, Ordering::SeqCst);
        bell::ring_engine();
        self.engine.take().unwrap().join().unwrap()
    }
}

impl Drop for Batched {
    /// Also when a test failed: its engine is not to hold the bell of the next.
    fn drop(&mut self) {
        if self.engine.is_some() {
            self.end();
        }
    }
}

fn ask(conn: &mut UnixStream, req: &Value) -> Value {
    write_frame(conn, K_REQUEST, req.to_string().as_bytes()).unwrap();
    let t0 = Instant::now();
    let (kind, reply) = read_frame(conn)
        .unwrap_or_else(|e| panic!("{req} was not answered in {:?}: {e}", t0.elapsed()))
        .expect("a reply");
    assert_eq!(kind, K_RESPONSE);
    serde_json::from_slice(&reply).unwrap()
}

/// Sends a motion sample every 5 ms, which rings nobody, until it is dropped: the inputs
/// that media is on the camera.
struct Trickle(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);

impl Trickle {
    fn start(b: &Batched) -> Self {
        let (tx, clock) = (b.tx.clone(), b.clock.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let sample = MotionSample {
                    mono_us: clock.mono_us(),
                    accel_g: [0.0, 0.0, 1.0],
                    gyro_dps: None,
                };
                if tx.send(Input::Motion(sample)).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Self(stop, Some(thread))
    }
}

impl Drop for Trickle {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        let _ = self.1.take().unwrap().join();
    }
}

/// The clips a test finds on the card: small files with the names of closed sets.
fn clips(sd: &Path, folder: &str, kind: &str, n: std::ops::Range<u32>) -> Vec<String> {
    let dir = sd.join(folder).join("Front");
    std::fs::create_dir_all(&dir).unwrap();
    n.map(|i| {
        let base = format!("{kind}20261201-09{i:02}00-{i:06}");
        std::fs::write(dir.join(format!("{base}F.mp4")), b"clip").unwrap();
        format!("{folder}/{base}")
    })
    .collect()
}

/// What the other tests stand on: an input that nobody rings for stays in the queue, and the
/// next ring has the engine take it, in the queue's order.
#[test]
fn what_rings_nobody_waits_for_the_batch_and_goes_first_then() {
    let b = Batched::start("batch-order", |_, _| {});
    // The engine is through its first pass and waits.
    let rates = || b.encoder.rates.lock().unwrap().len();
    assert!(send_now(&b.tx, Input::Heat(1, 1)));
    wait_for("the first step", SOON, || rates() > 0);
    std::thread::sleep(Duration::from_millis(100));
    let before = rates();
    b.tx.send(Input::Heat(2, 2)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rates(), before, "taken without a ring");
    let (rtx, rrx) = mpsc::channel();
    assert!(send_now(
        &b.tx,
        Input::Command(Command::Status { detail: false }, rtx)
    ));
    let r = rrx.recv_timeout(SOON).unwrap();
    // The step was in front of the command.
    assert_eq!(r["status"]["heat_step"], 2, "{r}");
    b.stop();
}

/// The bell is the process's, and a sender may outlive its engine: one whose queue is gone does
/// not wake the engine that runs now.
#[test]
fn who_has_no_queue_any_more_rings_nobody() {
    let b = Batched::start("batch-gone", |_, _| {});
    let (tx, rx) = queue();
    drop(rx);
    let rings = bell::rings();
    assert!(!send_now(&tx, Input::Tick(1)));
    assert_eq!(bell::rings(), rings);
    b.stop();
}

/// Every command of the socket, by way of the socket: also those whose answer needs several
/// steps of the card writer, each taken and followed up with an input.
#[test]
fn a_command_of_the_socket_is_answered_at_once() {
    let mut normal = Vec::new();
    let mut events = Vec::new();
    let b = Batched::start("batch-socket", |sd, _| {
        normal = clips(sd, "Normal", "NO", 1..9);
        events = clips(sd, "Event", "EV", 11..15);
    });
    let inputs = Trickle::start(&b);
    let (path, mut conn) = b.socket();
    for req in [
        json!({"op": "status"}),
        json!({"op": "status", "detail": true}),
        json!({"op": "moments"}),
        json!({"op": "open_files"}),
        json!({"op": "settings_get"}),
        json!({"op": "settings_patch", "values": {"audio": false}}),
        json!({"op": "time", "utc_offset_s": 3600, "source": "phone"}),
        json!({"op": "clock"}),
        json!({"op": "activity_verify"}),
        json!({"op": "heat", "step": 1}),
        json!({"op": "mark"}),
        json!({"op": "action", "name": "photo"}),
        json!({"op": "action", "name": "record_stop"}),
        json!({"op": "action", "name": "record_start"}),
    ] {
        let r = ask(&mut conn, &req);
        assert_eq!(r["ok"], true, "{req}: {r}");
    }
    // One step of the card writer per clip, and one to look for them.
    let r = ask(&mut conn, &json!({"op": "not_event", "ids": events}));
    assert_eq!(r["moved"].as_object().unwrap().len(), 4, "{r}");
    let r = ask(&mut conn, &json!({"op": "delete", "ids": normal}));
    assert_eq!(r["deleted"].as_array().unwrap().len(), 8, "{r}");
    // An old time: the answer is what the lookup on the card finds.
    let r = ask(&mut conn, &json!({"op": "mark", "at": 1_600_000_000}));
    assert_eq!(r["error"]["code"], "not_found", "{r}");
    // The format's end is the next tick's to find.
    let r = ask(&mut conn, &json!({"op": "action", "name": "format_sd"}));
    assert_eq!(r["ok"], true, "{r}");
    let _ = std::fs::remove_file(&path);
    drop(inputs);
    b.stop();
}

/// powerd's messages: a heat step, ACC, and the shutdown it waits for.
#[test]
fn powerd_is_answered_at_once() {
    let b = Batched::start("batch-powerd", |_, _| {});
    let sock =
        std::env::temp_dir().join(format!("eb-{}.sock", &dtt_core::encoding::random_id()[..8]));
    let listener = UnixListener::bind(&sock).unwrap();
    recorderd::powerd::spawn(sock.clone(), b.tx.clone(), b.clock.clone());
    let (mut conn, _) = listener.accept().unwrap();
    conn.set_read_timeout(Some(SOON)).unwrap();
    let mut lines = BufReader::new(conn.try_clone().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "participate recorderd");
    assert_eq!(lines.next().unwrap().unwrap(), "subscribe");
    let mut say = |v: Value| conn.write_all(format!("{v}\n").as_bytes()).unwrap();
    let rates = || b.encoder.rates.lock().unwrap().len();
    let before = rates();
    say(json!({"type": "state", "data": {"thermal": {"step": 3}}}));
    wait_for("the heat step", SOON, || rates() > before);
    say(json!({"type": "state", "data": {"power": {"acc": false}}}));
    b.push(
        "ACC",
        |p| matches!(p, Push::Event(EventKind::Power { change, .. }) if change == "acc_off"),
    );
    // The client writes `ready` by itself only at the end of the deadline.
    say(json!({"type": "prepare_shutdown", "reason": "acc_off", "deadline_ms": 120_000}));
    assert_eq!(lines.next().unwrap().unwrap(), "ready");
    assert!(!b.shared.recording.load(Ordering::Relaxed));
    let _ = std::fs::remove_file(&sock);
    b.stop();
}

/// A source that gives what the test sends it.
struct Told<T>(Receiver<T>);

impl Pmu for Told<(u64, PmuEvent)> {
    fn next_event(&mut self) -> std::io::Result<Option<(u64, PmuEvent)>> {
        Ok(self.0.recv().ok())
    }
}

impl GpsPort for Told<(u64, String)> {
    fn next_line(&mut self) -> std::io::Result<Option<(u64, String)>> {
        Ok(self.0.recv().ok())
    }
}

/// Power events, a card taken out and put in, a power loss: through the PMU's feed, and as the
/// card watcher sends them.
#[test]
fn a_power_or_card_event_is_taken_at_once() {
    let b = Batched::start("batch-pmu", |_, _| {});
    let (events, pmu) = mpsc::channel();
    start_sensor_feeds(None, None, Some(Box::new(Told(pmu))), &b.tx);
    let power = |want: &'static str| {
        b.push(
            want,
            move |p| matches!(p, Push::Event(EventKind::Power { change, .. }) if change == want),
        );
    };
    events.send((1, PmuEvent::AccOn)).unwrap();
    power("acc_on");
    events.send((2, PmuEvent::ParkingStart)).unwrap();
    power("parking_start");
    // The engine looks at the card itself: it is there, so this event is out of date.
    assert!(send_now(&b.tx, Input::Pmu(3, PmuEvent::SdRemoved)));
    events.send((4, PmuEvent::PowerLossWarning)).unwrap();
    power("shutdown_pending");
    wait_for("the stop", SOON, || {
        !b.shared.recording.load(Ordering::Relaxed)
    });
    b.stop();
}

/// The first fix sets a clock that was never set: at its RMC sentence, to the time that
/// sentence arrived with.
#[test]
fn a_fix_sets_the_clock_at_once() {
    let b = Batched::start("batch-gps", |_, spec| spec.clock_valid = false);
    let (lines, gps) = mpsc::channel();
    start_sensor_feeds(Some(Box::new(Told(gps))), None, None, &b.tx);
    // No clock and no speed in it: it rings nobody.
    let rings = bell::rings();
    lines
        .send((1_000_000, perf::nmea::sentence("GPGSV,1,1,00")))
        .unwrap();
    let rmc = "GNRMC,090000.00,A,1258.0000,N,07736.0000,E,0.0,0.0,191226,,,A";
    lines.send((2_000_000, perf::nmea::sentence(rmc))).unwrap();
    b.push("the clock", |p| matches!(p, Push::Clock { .. }));
    assert_eq!(bell::rings() - rings, 1);
    // 2026-12-19T09:00:00Z at 2 s on the monotonic clock, however late the engine came to it.
    assert_eq!(b.clock.utc_us_at(2_000_000), 1_797_670_800_000_000);
    b.stop();
}

/// The tick rings: what is looked at once a second (a running format, the streams, the
/// stamp's clock, the pushed state) stays punctual.
#[test]
fn a_tick_is_taken_when_it_comes() {
    let b = Batched::start("batch-tick", |_, _| {});
    let wall: Arc<dyn Clock> = Arc::new(common::Wall(Instant::now()));
    start_tick(b.tx.clone(), wall, b.shared.clone());
    let frames = || b.encoder.overlays.lock().unwrap().len();
    wait_for("two ticks", SOON, || frames() >= 2);
    b.stop();
}

/// Frames of 100 kB, as many as the test asks for.
struct Frames(Receiver<u64>);

impl VideoSource for Frames {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: StreamId::FRONT_MAIN,
            fps: 30.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> std::io::Result<Option<AccessUnit>> {
        Ok(self.0.recv().ok().map(|n| AccessUnit {
            stream: StreamId::FRONT_MAIN,
            pts_us: n * 33_333,
            key: true,
            data: vec![0; 100_000].into(),
        }))
    }
}

/// Media rings nobody, until the queue holds 4 MiB of it: the engine then takes all of it
/// long before the 16 MiB the queue may hold, and nothing is dropped.
#[test]
fn a_queue_that_fills_ends_the_batch() {
    let b = Batched::start("batch-bytes", |_, _| {});
    let (frames, source) = mpsc::channel();
    start_media_feeds(vec![Box::new(Frames(source))], None, &b.tx, None);
    let queued = || QUEUED_BYTES.load(Ordering::Relaxed);
    // The engine is asleep: 40 frames stay.
    std::thread::sleep(Duration::from_millis(200));
    (0..40).for_each(|n| frames.send(n).unwrap());
    wait_for("40 frames queued", SOON, || queued() == 4_000_000);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(queued(), 4_000_000);
    (40..45).for_each(|n| frames.send(n).unwrap());
    wait_for("the queue to be taken", SOON, || queued() <= 400_000);
    assert_eq!(recorderd::runner::DROPPED.load(Ordering::Relaxed), 0);
    b.stop();
}

struct Plugged(Arc<AtomicBool>);

impl RearSignal for Plugged {
    fn status(&mut self) -> Option<u32> {
        Some(if self.0.load(Ordering::SeqCst) { 2 } else { 1 })
    }
}

/// A rear camera plugged in is recorded from the poller's read on: every read rings.
#[test]
fn rear_presence_is_judged_at_every_read() {
    static STOP: AtomicBool = AtomicBool::new(false);
    let b = Batched::start_with(
        "batch-rear",
        |_, _| {},
        |e| {
            e.set_rear_presence(PresenceConfig {
                connect_after_us: 500_000,
                disconnect_after_us: 500_000,
                first_decision_us: 500_000,
                ..PresenceConfig::default()
            });
        },
    );
    let wall: Arc<dyn Clock> = Arc::new(common::Wall(Instant::now()));
    let plugged = Arc::new(AtomicBool::new(false));
    spawn_poller(
        Box::new(Plugged(plugged.clone())),
        b.tx.clone(),
        wall,
        &STOP,
    )
    .unwrap();
    let absent = || b.shared.rear_absent.load(Ordering::Relaxed);
    wait_for("not connected", SOON, absent);
    plugged.store(true, Ordering::SeqCst);
    wait_for("connected", SOON, || !absent());
    STOP.store(true, Ordering::Relaxed);
    b.stop();
}

/// From the sample that begins an impact to the one that reports it the engine takes every
/// input: the clips are protected when they were without batches, 300 ms after it began.
#[test]
fn an_impact_under_way_ends_the_batches_until_it_is_reported() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("batch-impact");
    let env =
        recorderd::simulation::build(&common::spec(2), &dir.join("sd"), &dir.join("data")).unwrap();
    let mut e = env.engine;
    let sample = |ms: u64, x: f32| {
        Input::Motion(MotionSample {
            mono_us: ms * 1000,
            accel_g: [x, 0.0, 1.0],
            gyro_dps: None,
        })
    };
    for i in 0..100 {
        e.handle(sample(i * 10, 0.0));
        assert!(!e.takes_each_input());
    }
    let mut reported = None;
    for i in 100..200 {
        e.handle(sample(i * 10, if i < 105 { 3.0 } else { 0.0 }));
        if e.counters.impacts == 1 {
            reported = Some(i * 10 - 1000);
            break;
        }
        assert!(e.takes_each_input(), "sample {i}");
    }
    assert_eq!(reported, Some(310), "the first sample after 300 ms");
    assert!(!e.takes_each_input());
    let _ = std::fs::remove_dir_all(&dir);
}

/// No wake-up is lost between the engine's last look into the queue and its wait: one sender,
/// whose next command comes 0 to 25 us after the answer to the one before, so that the ring
/// falls on every point of the engine's way to sleep. Nobody else rings, so one that is lost
/// is an answer that does not come.
#[test]
fn no_ring_is_lost_on_the_engine_s_way_to_sleep() {
    const ROUNDS: u32 = 20_000;
    let b = Batched::start("batch-race", |_, _| {});
    for i in 0..ROUNDS {
        let (rtx, rrx) = mpsc::channel();
        assert!(send_now(&b.tx, Input::Command(Command::OpenFiles, rtx)));
        rrx.recv_timeout(SOON)
            .unwrap_or_else(|e| panic!("round {i}: {e}"));
        let t0 = Instant::now();
        let pause = Duration::from_nanos(u64::from(i * 7 % 501) * 50);
        while t0.elapsed() < pause {
            std::hint::spin_loop();
        }
    }
    b.stop();
}
