//! Live manager: viewer limit, `rtsp 1` on the first viewer, `rtsp 0` after
//! the off-delay once the last viewer leaves, and the 502 when the camera's
//! RTSP server cannot be reached (after the retries).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camweb::device::{DevResult, Device};
use camweb::live::LiveManager;
use camweb::server::{App, serve};
use camweb::state::AppState;

#[derive(Default)]
struct FakeDev {
    fifo: Mutex<Vec<String>>,
    sd: PathBuf,
}

impl Device for FakeDev {
    fn nv_get(&self, _: i64, _: &str) -> DevResult<String> {
        Ok(String::new())
    }
    fn nv_set(&self, _: i64, _: &str, _: &str) -> DevResult<()> {
        Ok(())
    }
    fn nv_dump(&self, _: i64) -> DevResult<BTreeMap<String, String>> {
        Ok(BTreeMap::new())
    }
    fn fifo(&self, cmd: &str) -> DevResult<()> {
        self.fifo.lock().expect("lock").push(cmd.to_string());
        Ok(())
    }
    fn set_clock(&self, _: i64, _: &str) -> DevResult<()> {
        Ok(())
    }
    fn reboot(&self) -> DevResult<()> {
        Ok(())
    }
    fn sd_root(&self) -> &Path {
        &self.sd
    }
    fn sd_mounted(&self) -> bool {
        false
    }
    fn rtsp_url(&self, _: &str) -> String {
        "rtsp://127.0.0.1:1/unavailable".into()
    }
    fn fw_version(&self) -> String {
        String::new()
    }
    fn recording(&self) -> (bool, bool) {
        (false, false)
    }
}

fn cmds(d: &FakeDev) -> Vec<String> {
    d.fifo.lock().expect("lock").clone()
}

#[test]
fn rtsp_on_off_with_delay() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let dev = Arc::new(FakeDev::default());
        let m = LiveManager::with_off_delay(dev.clone(), true, 2, Duration::from_millis(200));
        let a = m.acquire().expect("first");
        let b = m.acquire().expect("second");
        assert_eq!(m.acquire().err(), Some("too many live viewers"));
        assert_eq!(cmds(&dev), ["rtsp 1"]);
        drop(a);
        drop(b);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(cmds(&dev), ["rtsp 1"], "turned off before the delay");
        // A new viewer within the delay cancels the pending off.
        let c = m.acquire().expect("third");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(cmds(&dev), ["rtsp 1", "rtsp 1"]);
        drop(c);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(cmds(&dev), ["rtsp 1", "rtsp 1", "rtsp 0"]);
        assert_eq!(m.viewers(), 0);
    });
    // Without control (mock mode), no FIFO commands.
    let dev = Arc::new(FakeDev::default());
    let m = LiveManager::new(dev.clone(), false, 2);
    drop(m.acquire().expect("acquire"));
    assert!(cmds(&dev).is_empty());
}

#[test]
fn live_unavailable_is_502_after_retries() {
    let dev = Arc::new(FakeDev::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let d = dev.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let live = LiveManager::new(d.clone(), false, 2);
            let state = Arc::new(AppState::new(d, None, live, String::new()));
            let l = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            tx.send((l.local_addr().expect("addr"), state.clone()))
                .expect("send");
            serve(l, App::new(state)).await;
        });
    });
    let (addr, state) = rx.recv().expect("start");
    let t0 = std::time::Instant::now();
    let r = common::get(addr, "/api/live?cam=front");
    assert_eq!(r.status, 502);
    assert_eq!(
        r.text(),
        "live stream unavailable: dial tcp 127.0.0.1:1: connect: connection refused\n"
    );
    assert!(
        t0.elapsed() >= Duration::from_secs(3),
        "4 attempts, 1 s apart"
    );
    assert_eq!(state.live.viewers(), 0);
    // No debug route outside mock mode; SD not mounted blocks uploads.
    assert_eq!(common::get(addr, "/api/debug/fifo").status, 404);
    let r = common::request(
        addr,
        "PUT",
        "/api/firmware",
        &[("X-Camweb", "1")],
        Some(b"x"),
    );
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (503, serde_json::json!("SD card not mounted"))
    );
}
