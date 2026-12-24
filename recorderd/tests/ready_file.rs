//! The ready file (`--ready-file`): the supervisor takes a start that never makes it for a
//! failed one, and after two of those the stock recorder records. It comes with the first clip;
//! without a card, once frames have come for five seconds.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::tempdir;
use recorderd::engine::{Engine, Input};
use recorderd::hal::PmuEvent;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};

/// Whether the file is there at 3 s and at the end of a 12 s run.
fn ready(tag: &str, card: bool) -> (bool, bool) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(12), &sd, &data).unwrap();
    let mut engine = env.engine;
    let file = dir.join("ready");
    engine.set_ready_file(file.clone());
    if !card {
        env.storage.present.store(false, Ordering::Relaxed);
        engine.handle(Input::Pmu(0, PmuEvent::SdRemoved));
    }
    let early = Arc::new(Mutex::new(false));
    let (seen, at) = (early.clone(), file.clone());
    let hooks: Vec<Hook> = vec![(
        3_000_000,
        Box::new(move |_: &mut Engine| *seen.lock().unwrap() = at.exists()),
    )];
    let (_tx, rx) = queue();
    let opts = SimOptions {
        hooks,
        ..Default::default()
    };
    run_merged(&mut engine, &env.clock, env.sources, &rx, opts).unwrap();
    engine.shutdown();
    let r = (*early.lock().unwrap(), file.exists());
    let _ = std::fs::remove_dir_all(&dir);
    r
}

#[test]
fn the_ready_file_comes_with_the_first_clip_or_without_a_card_a_little_later() {
    assert_eq!(ready("ready-card", true), (true, true));
    assert_eq!(ready("ready-no-card", false), (false, true));
}
