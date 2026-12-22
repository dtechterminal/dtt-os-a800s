//! How the engine's batches end (README "Engine in batches"): a stop signal ends one at once,
//! and without a bell there are none. One test, and a test binary of its own: the signal, the
//! stop flag and the decision to give the batches up are the whole process's.

mod common;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::tempdir;
use recorderd::bell;
use recorderd::engine::{Command, Input};
use recorderd::runner::{queue, run_engine, send_now};
use recorderd::sys::{STOP, install_stop_signals};

/// A batch that ends in no test, and what counts as at once.
const BATCH: Duration = Duration::from_secs(60);
const SOON: Duration = Duration::from_secs(20);

#[test]
fn a_signal_ends_a_batch_and_without_a_bell_there_are_none() {
    let dir = tempdir("batch-ends");
    let env =
        recorderd::simulation::build(&common::spec(2), &dir.join("sd"), &dir.join("data")).unwrap();
    let mut engine = env.engine;
    let (tx, rx) = queue();

    // The supervisor's stop, with nothing else going on.
    install_stop_signals();
    let signal = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(200));
        // SAFETY: a signal to this process, whose handler is installed.
        assert_eq!(unsafe { libc::kill(libc::getpid(), libc::SIGTERM) }, 0);
    });
    let t0 = Instant::now();
    run_engine(&mut engine, &rx, &STOP, bell::engine(), || BATCH);
    assert!(STOP.load(Ordering::SeqCst));
    assert!(t0.elapsed() < SOON, "{:?}", t0.elapsed());
    signal.join().unwrap();

    // No bell (no descriptor left, say): each input is taken as it comes, also one that rings
    // nobody.
    let stop = AtomicBool::new(false);
    let answered = std::thread::spawn(move || {
        let mut got = 0;
        for _ in 0..20 {
            let (rtx, rrx) = mpsc::channel();
            tx.send(Input::Command(Command::OpenFiles, rtx)).unwrap();
            got += u32::from(rrx.recv_timeout(SOON).is_ok());
        }
        // The last sender goes: the engine's loop ends.
        got
    });
    let none = Err(io::Error::other("none in this test"));
    run_engine(&mut engine, &rx, &stop, none, || BATCH);
    assert_eq!(answered.join().unwrap(), 20);

    // Given up for good, also where there is a bell.
    let (tx, rx) = queue();
    let last = std::thread::spawn(move || {
        let (rtx, rrx) = mpsc::channel();
        tx.send(Input::Command(Command::OpenFiles, rtx)).unwrap();
        let first = rrx.recv_timeout(SOON).is_ok();
        let (rtx, rrx) = mpsc::channel();
        assert!(send_now(&tx, Input::Command(Command::OpenFiles, rtx)));
        first && rrx.recv_timeout(SOON).is_ok()
    });
    run_engine(&mut engine, &rx, &stop, bell::engine(), || BATCH);
    assert!(last.join().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}
