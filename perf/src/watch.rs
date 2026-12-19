//! Watches the recording folders for new clip files (Phase 1 sidecars, [`crate::sidecar`]).
//! inotify on Linux (`IN_CREATE`, `IN_MOVED_TO`); elsewhere, and for folders inotify could not
//! watch, a poll once a second that reads a folder only when its modification time changed.
//! Folders that do not exist yet (no card, cardv has not made them) are retried every 10 s.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use dtt_core::media::{Camera, Category};

use crate::sidecar::VIDEO_CATEGORIES;

/// A new file: category and camera of its folder, and its name.
pub type NewFile = (Category, Camera, String);

struct Polled {
    cat: Category,
    cam: Camera,
    path: PathBuf,
    mtime: Option<SystemTime>,
    names: Option<HashSet<String>>,
    /// Seen missing since start: files found when it appears are new (a fresh card).
    was_missing: bool,
}

/// The watcher.
pub struct Watcher {
    dirs: Vec<Polled>,
    #[cfg(target_os = "linux")]
    ino: Option<inotify::Inotify>,
    last_retry: Option<Instant>,
    pending: Vec<NewFile>,
}

impl Watcher {
    /// Watches every video folder under the SD root `sd`.
    pub fn new(sd: &Path) -> Watcher {
        let mut dirs = Vec::new();
        for cat in VIDEO_CATEGORIES {
            for cam in [Camera::Front, Camera::Rear] {
                dirs.push(Polled {
                    cat,
                    cam,
                    path: sd.join(cat.folder()).join(cam.folder()),
                    mtime: None,
                    names: None,
                    was_missing: false,
                });
            }
        }
        let mut w = Watcher {
            dirs,
            #[cfg(target_os = "linux")]
            ino: inotify::Inotify::new(),
            last_retry: None,
            pending: Vec::new(),
        };
        w.retry();
        w
    }

    /// The descriptor to poll for readability (inotify), if any.
    pub fn fd(&self) -> Option<i32> {
        #[cfg(target_os = "linux")]
        {
            self.ino.as_ref().map(inotify::Inotify::fd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    fn retry(&mut self) {
        self.last_retry = Some(Instant::now());
        for i in 0..self.dirs.len() {
            let exists = self.dirs[i].path.is_dir();
            if !exists {
                self.dirs[i].was_missing = true;
                self.dirs[i].names = None;
                continue;
            }
            if self.dirs[i].names.is_some() {
                continue;
            }
            #[cfg(target_os = "linux")]
            if let Some(ino) = self.ino.as_mut()
                && !ino.watching(i)
            {
                ino.add(i, &self.dirs[i].path);
            }
            // Files already there are not new, unless the folder appeared after start.
            let d = &mut self.dirs[i];
            d.mtime = mtime(&d.path);
            let names = read_names(&d.path).unwrap_or_default();
            if d.was_missing {
                let mut v: Vec<&String> = names.iter().collect();
                v.sort();
                self.pending
                    .extend(v.into_iter().map(|n| (d.cat, d.cam, n.clone())));
            }
            d.names = Some(names);
        }
    }

    fn watched(&self, _i: usize) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.ino.as_ref().is_some_and(|n| n.watching(_i))
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Reads inotify events (call when [`Watcher::fd`] is readable).
    pub fn on_ready(&mut self) -> Vec<NewFile> {
        #[cfg(target_os = "linux")]
        if let Some(ino) = self.ino.as_mut() {
            return ino
                .read()
                .into_iter()
                .filter_map(|(i, name)| {
                    let d = self.dirs.get(i)?;
                    Some((d.cat, d.cam, name))
                })
                .collect();
        }
        Vec::new()
    }

    /// Once a second: polls folders inotify does not cover and retries missing ones.
    pub fn tick(&mut self) -> Vec<NewFile> {
        if self.last_retry.is_none_or(|t| t.elapsed().as_secs() >= 10) {
            self.retry();
        }
        let mut out = std::mem::take(&mut self.pending);
        for i in 0..self.dirs.len() {
            if self.watched(i) {
                continue;
            }
            let d = &mut self.dirs[i];
            let m = mtime(&d.path);
            if m.is_none() || d.names.is_none() {
                continue;
            }
            if m == d.mtime && d.names.is_some() {
                continue;
            }
            d.mtime = m;
            let now = read_names(&d.path).unwrap_or_default();
            if let Some(old) = &d.names {
                let mut new: Vec<&String> = now.difference(old).collect();
                new.sort();
                out.extend(new.into_iter().map(|n| (d.cat, d.cam, n.clone())));
            }
            d.names = Some(now);
        }
        out
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn read_names(p: &Path) -> Option<HashSet<String>> {
    Some(
        std::fs::read_dir(p)
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
    )
}

#[cfg(target_os = "linux")]
mod inotify {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::ffi::OsStrExt;

    pub struct Inotify {
        fd: i32,
        wds: HashMap<i32, usize>,
    }

    impl Inotify {
        pub fn new() -> Option<Inotify> {
            // SAFETY: inotify_init1 returns a new descriptor or -1.
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            (fd >= 0).then(|| Inotify {
                fd,
                wds: HashMap::new(),
            })
        }

        pub fn fd(&self) -> i32 {
            self.fd
        }

        pub fn watching(&self, i: usize) -> bool {
            self.wds.values().any(|v| *v == i)
        }

        pub fn add(&mut self, i: usize, p: &Path) {
            let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
                return;
            };
            // SAFETY: valid descriptor and NUL-terminated path.
            let wd = unsafe {
                libc::inotify_add_watch(self.fd, c.as_ptr(), libc::IN_CREATE | libc::IN_MOVED_TO)
            };
            if wd >= 0 {
                self.wds.insert(wd, i);
            }
        }

        pub fn read(&mut self) -> Vec<(usize, String)> {
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                // SAFETY: reading into a buffer we own.
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                let n = n as usize;
                let mut off = 0;
                let head = std::mem::size_of::<libc::inotify_event>();
                while off + head <= n {
                    // SAFETY: the kernel writes whole events; read_unaligned copes with
                    // alignment.
                    let ev: libc::inotify_event =
                        unsafe { std::ptr::read_unaligned(buf[off..].as_ptr().cast()) };
                    let len = ev.len as usize;
                    let name = &buf[off + head..(off + head + len).min(n)];
                    let name = name.split(|b| *b == 0).next().unwrap_or(&[]);
                    if ev.mask & libc::IN_IGNORED != 0 {
                        self.wds.remove(&ev.wd);
                    } else if let Some(i) = self.wds.get(&ev.wd)
                        && !name.is_empty()
                    {
                        out.push((*i, String::from_utf8_lossy(name).into_owned()));
                    }
                    off += head + len;
                }
            }
            out
        }
    }

    impl Drop for Inotify {
        fn drop(&mut self) {
            // SAFETY: our descriptor.
            unsafe { libc::close(self.fd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_only_new_files() {
        let sd = std::env::temp_dir().join(format!("perf-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sd);
        std::fs::create_dir_all(sd.join("Normal/Front")).unwrap();
        std::fs::write(sd.join("Normal/Front/old.mp4"), b"").unwrap();
        let mut w = Watcher::new(&sd);
        assert!(w.tick().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(sd.join("Normal/Front/NO20261218-100000-000007F.mp4"), b"").unwrap();
        let mut got = w.on_ready();
        // Some file systems keep whole-second folder times: wait for the time to move.
        for _ in 0..30 {
            got.extend(w.tick());
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            let _ = std::fs::File::create(sd.join("Normal/Front/NO20261218-100000-000007F.mp4"));
        }
        assert_eq!(
            got,
            vec![(
                Category::Normal,
                Camera::Front,
                "NO20261218-100000-000007F.mp4".to_string()
            )]
        );
        // A folder that appears later (fresh card): its first file is new.
        std::fs::create_dir_all(sd.join("Event/Back")).unwrap();
        std::fs::write(sd.join("Event/Back/EV20261218-100100-000008B.mp4"), b"").unwrap();
        w.last_retry = None;
        assert_eq!(
            w.tick(),
            vec![(
                Category::Event,
                Camera::Rear,
                "EV20261218-100100-000008B.mp4".to_string()
            )]
        );
        let _ = std::fs::remove_dir_all(&sd);
    }
}
