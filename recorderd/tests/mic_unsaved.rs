//! `mic_idle` and a setting that cannot be saved (`/data` full or not writable): the microphone
//! follows the setting the engine goes by, which is the new one, saved or not. One test, and a
//! test binary of its own: the switch and the feeds are process-wide.

mod common;

use std::io;
use std::time::Duration;

use common::{tempdir, wait_for};
use recorderd::engine::{Command, Engine};
use recorderd::hal::{AudioConfig, AudioFrame, AudioSource};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::pipeline::AUDIO_SLOT;
use recorderd::runner::{queue, start_media_feeds};
use recorderd::tune::TUNE;
use serde_json::{Value, json};

const SOON: Duration = Duration::from_secs(20);

/// A microphone that always has a frame, one every 10 ms.
struct Mic(u64);

impl AudioSource for Mic {
    fn config(&self) -> AudioConfig {
        unreachable!("the feed does not ask")
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        std::thread::sleep(Duration::from_millis(10));
        self.0 += 1;
        Ok(Some(AudioFrame {
            pts_us: self.0 * 10_000,
            data: vec![0; 8],
        }))
    }
}

fn is(state: FeedState) {
    wait_for(&format!("the microphone: {state:?}"), SOON, || {
        FEEDS[AUDIO_SLOT].snapshot().state == state
    });
}

fn sound(e: &mut Engine, on: bool) -> Value {
    let values = json!({"audio": on}).as_object().unwrap().clone();
    e.command(Command::SettingsPatch { values, by: None })
}

#[test]
fn the_microphone_follows_a_setting_that_could_not_be_saved() {
    let dir = tempdir("mic-unsaved");
    let data = dir.join("data");
    let env = recorderd::simulation::build(&common::spec(2), &dir.join("sd"), &data).unwrap();
    let mut e = env.engine;
    let (tx, _rx) = queue();
    start_media_feeds(Vec::new(), Some(Box::new(Mic(0))), &tx, None);
    TUNE.set("mic_idle=1").unwrap();
    let r = sound(&mut e, false);
    assert_eq!(r["ok"], true, "{r}");
    is(FeedState::Idle);

    // A directory in the file's place: no save succeeds, whoever runs the test.
    let file = data.join("recorderd.json");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir_all(file.join("in-the-way")).unwrap();
    let on = |e: &mut Engine| {
        e.command(Command::SettingsGet)["values"]["audio"]
            .as_bool()
            .unwrap()
    };
    let unsaved = |r: Value| assert_eq!(r["error"]["code"], "unavailable", "{r}");

    unsaved(sound(&mut e, true));
    assert!(on(&mut e));
    is(FeedState::Running);
    unsaved(sound(&mut e, false));
    assert!(!on(&mut e));
    is(FeedState::Idle);
    // The factory reset turns sound on.
    unsaved(e.command(Command::Action {
        name: "reset_settings".into(),
        by: None,
    }));
    assert!(on(&mut e));
    is(FeedState::Running);
    TUNE.set("mic_idle=0").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
