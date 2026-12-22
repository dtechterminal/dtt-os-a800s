//! S11: the hash-chained activity log (deletes, formats, settings changes, protection
//! changes, recoveries) in `/data/activity.jsonl`.
//!
//! Each line is `<hash> <entry JSON>\n`, where
//! `hash = SHA-256(lv_cat(["dtt-activity-v1", prev_hash_hex, entry_json]))` and the first
//! entry's `prev_hash_hex` is 64 zeros. The entry JSON is hashed as the exact bytes on the line,
//! so no canonical form is needed. Changing, inserting or removing any line breaks every later
//! hash. Removing lines from the end cannot be seen from the chain alone, so recorderd also
//! writes `checkpoint` entries (at start, at clean stop and every [`CHECKPOINT_EVERY`] entries)
//! that sign `lv_cat(["dtt-activity-checkpoint-v1", seq, hash])` with the device key. A phone
//! that remembers the newest checkpoint it has seen can detect a rollback past it.
//!
//! `/data` is small, so the log is two files at most: past [`ROTATE_BYTES`] it becomes
//! [`OLD_FILE`] and a new chain starts, whose first entry (`rotate`) signs where the old one
//! ended ([`ActivityLog::rotate_if_due`]).
//!
//! The device key is on the camera, so someone with physical access to the camera (not just the
//! card) can rewrite the log (S8: no secure boot). The log stays in `/data` (UBI), not on the
//! SD card.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};

use dtt_core::encoding::{b64u, hex, lv_cat, sha256, unb64u};
use dtt_core::incident::DeviceKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Domain label of entry hashes.
pub const ENTRY_LABEL: &[u8] = b"dtt-activity-v1";
/// Domain label of checkpoint signatures.
pub const CHECKPOINT_LABEL: &[u8] = b"dtt-activity-checkpoint-v1";
/// A checkpoint after this many entries.
pub const CHECKPOINT_EVERY: u64 = 64;
/// A log longer than this is rotated ([`ActivityLog::rotate_if_due`]).
pub const ROTATE_BYTES: u64 = 512 * 1024;
/// The file before the current one, beside it.
pub const OLD_FILE: &str = "activity.1.jsonl";
/// A log that could not be read, beside the current one.
pub const BAD_FILE: &str = "activity.bad.jsonl";
/// The kind of a rotated log's first entry.
const ROTATE: &str = "rotate";
/// Hash before the first entry.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// One entry. Field order is the order written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// 1, 2, …
    pub seq: u64,
    /// Camera time (RFC 3339).
    pub at: String,
    /// Whether the camera clock was valid.
    pub time_valid: bool,
    /// GPS time beside the camera clock, when there is a recent fix (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gps_at: Option<String>,
    /// `boot`, `stop`, `checkpoint`, `rotate`, `delete`, `format`, `settings`, `protect`, `not_event`,
    /// `recover`, `time`.
    pub kind: String,
    /// Who asked: `recorderd` (own decision), `camweb:<kid>`, `button`.
    pub by: String,
    /// Kind-specific data.
    pub data: Value,
}

fn chain_hash(prev: &str, entry_json: &[u8]) -> String {
    hex(&sha256(&lv_cat(&[
        ENTRY_LABEL,
        prev.as_bytes(),
        entry_json,
    ])))
}

fn checkpoint_message(seq: u64, hash: &str) -> Vec<u8> {
    lv_cat(&[
        CHECKPOINT_LABEL,
        seq.to_string().as_bytes(),
        hash.as_bytes(),
    ])
}

/// Entry `e` as a line of the log after `prev`, and its hash.
fn line_of(prev: &str, e: &Entry) -> io::Result<(String, Vec<u8>)> {
    let json = serde_json::to_vec(e).map_err(io::Error::other)?;
    let hash = chain_hash(prev, &json);
    let mut line = Vec::with_capacity(json.len() + 66);
    line.extend_from_slice(hash.as_bytes());
    line.push(b' ');
    line.extend_from_slice(&json);
    line.push(b'\n');
    Ok((hash, line))
}

/// The writer.
///
/// The log never stops the recorder: whatever is wrong with the file, [`ActivityLog::open`]
/// gives a log. One that could not be opened refuses every entry with an error.
pub struct ActivityLog {
    path: PathBuf,
    file: Option<File>,
    /// Bytes of whole lines in the file.
    len: u64,
    /// The file may hold more than that: a failed append that could not be cut off again.
    torn: bool,
    head: String,
    seq: u64,
    /// The device key named by the newest signed entry.
    key_id: Option<String>,
    since_checkpoint: u64,
}

impl ActivityLog {
    /// Opens (or creates) the log and checks the whole chain. A broken chain is not repaired:
    /// it is reported and a new chain segment is not started over it; the caller logs the
    /// failure and continues appending to the existing head, so the break stays visible.
    ///
    /// A file that cannot be read is moved aside to [`BAD_FILE`] and a new log is started; the
    /// problem says so.
    pub fn open(path: &Path) -> (Self, Verification) {
        let mut problem = None;
        let mut read = Self::read(path);
        if let Err(e) = &read {
            let aside = path.with_file_name(BAD_FILE);
            problem = Some(match std::fs::rename(path, &aside) {
                Ok(()) => format!("the log could not be read ({e}); moved to {BAD_FILE}"),
                Err(r) => format!("the log could not be read ({e}) or moved aside ({r})"),
            });
            read = Self::read(path);
        }
        let (file, checked) = match read {
            Ok((f, c)) => (Some(f), c),
            Err(_) => (None, Checked::default()),
        };
        let mut v = checked.v;
        if problem.is_some() {
            v.problem = problem;
        }
        let log = Self {
            path: path.to_owned(),
            file,
            len: checked.len,
            torn: false,
            head: v.head.clone(),
            seq: v.last_seq,
            key_id: checked.key_id,
            since_checkpoint: 0,
        };
        (log, v)
    }

    /// The file, open for appending, and what is in it.
    fn read(path: &Path) -> io::Result<(File, Checked)> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        // A power cut can leave a partial last line: drop it (it was never acknowledged).
        let c = check(&file, None, false)?;
        if file.metadata()?.len() > c.len {
            file.set_len(c.len)?;
            file.sync_all()?;
        }
        Ok((file, c))
    }

    /// Path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Head hash and sequence.
    pub fn head(&self) -> (u64, &str) {
        (self.seq, &self.head)
    }

    /// Appends one entry and syncs it. Returns its hash. After an error the file ends with
    /// the entry before, so the next one still continues the chain.
    pub fn append(
        &mut self,
        at: &str,
        time_valid: bool,
        gps_at: Option<String>,
        kind: &str,
        by: &str,
        data: Value,
    ) -> io::Result<String> {
        let e = Entry {
            seq: self.seq + 1,
            at: at.to_owned(),
            time_valid,
            gps_at,
            kind: kind.to_owned(),
            by: by.to_owned(),
            data,
        };
        let (hash, line) = line_of(&self.head, &e)?;
        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::other("the log is not open"));
        };
        if self.torn {
            file.set_len(self.len)?;
            self.torn = false;
        }
        if let Err(e) = file.write_all(&line).and_then(|()| file.sync_data()) {
            // Part of the line may be in the file, or all of it and not on the flash.
            self.torn = file.set_len(self.len).is_err();
            return Err(e);
        }
        self.len += line.len() as u64;
        self.seq = e.seq;
        self.head = hash.clone();
        self.since_checkpoint += 1;
        Ok(hash)
    }

    /// The signature of `key` over the current head, as the data of a signed entry.
    fn signed_head(&self, key: &DeviceKey) -> Value {
        let sig = key.sign(&checkpoint_message(self.seq, &self.head));
        serde_json::json!({
            "head_seq": self.seq,
            "head": self.head,
            "device_key_id": key.key_id(),
            "sig": b64u(&sig),
        })
    }

    /// Appends a signed checkpoint over the current head.
    pub fn checkpoint(
        &mut self,
        at: &str,
        time_valid: bool,
        key: &DeviceKey,
    ) -> io::Result<String> {
        let data = self.signed_head(key);
        let h = self.append(at, time_valid, None, "checkpoint", "recorderd", data)?;
        self.key_id = Some(key.key_id());
        self.since_checkpoint = 0;
        Ok(h)
    }

    /// Whether a periodic checkpoint is due.
    pub fn checkpoint_due(&self) -> bool {
        self.since_checkpoint >= CHECKPOINT_EVERY
    }

    /// Starts a new file when this one is longer than [`ROTATE_BYTES`], or when its signed
    /// entries are another device key's (they would not verify beside those of `key`). Called
    /// at the start and when a checkpoint is due. Whether it did.
    ///
    /// The old file becomes [`OLD_FILE`], in place of the one before it. The new chain starts
    /// at [`GENESIS`] with a `rotate` entry: the old one's last sequence number and hash,
    /// signed like a checkpoint. The log keeps its name through all of it, and after an error
    /// or a power cut the old file goes on.
    pub fn rotate_if_due(
        &mut self,
        at: &str,
        time_valid: bool,
        key: &DeviceKey,
    ) -> io::Result<bool> {
        let id = key.key_id();
        let other_key = self.key_id.as_ref().is_some_and(|k| *k != id);
        if self.file.is_none() || (self.len <= ROTATE_BYTES && !other_key) {
            return Ok(false);
        }
        let first = Entry {
            seq: 1,
            at: at.to_owned(),
            time_valid,
            gps_at: None,
            kind: ROTATE.to_owned(),
            by: "recorderd".to_owned(),
            data: self.signed_head(key),
        };
        let (hash, line) = line_of(GENESIS, &first)?;
        let old = self.path.with_file_name(OLD_FILE);
        let tmp = self.path.with_extension("tmp");
        // First of all, on a full volume: this is where the room comes from.
        match std::fs::remove_file(&old) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::fs::hard_link(&self.path, &old)?;
        let _ = std::fs::remove_file(&tmp);
        let made = (|| {
            let mut f = OpenOptions::new()
                .create_new(true)
                .append(true)
                .open(&tmp)?;
            f.write_all(&line)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)?;
            Ok::<_, io::Error>(f)
        })();
        let file = made.inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        if let Some(dir) = self.path.parent() {
            crate::sys::sync_dir(dir);
        }
        self.file = Some(file);
        self.len = line.len() as u64;
        self.torn = false;
        self.head = hash;
        self.seq = 1;
        self.key_id = Some(id);
        self.since_checkpoint = 0;
        Ok(true)
    }
}

/// Result of checking a log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Verification {
    /// Entries read.
    pub entries: u64,
    /// Sequence of the last good entry.
    pub last_seq: u64,
    /// Hash of the last good entry.
    pub head: String,
    /// Checkpoints whose signature verified.
    pub checkpoints_ok: u64,
    /// The first problem (line number and why), if any.
    pub problem: Option<String>,
}

impl Default for Verification {
    fn default() -> Self {
        Self::empty()
    }
}

impl Verification {
    /// Of a log with no line.
    fn empty() -> Self {
        Self {
            entries: 0,
            last_seq: 0,
            head: GENESIS.to_owned(),
            checkpoints_ok: 0,
            problem: None,
        }
    }

    /// True when the whole log checked out.
    pub fn ok(&self) -> bool {
        self.problem.is_none()
    }
}

/// Checks a chain line by line.
struct Verifier {
    v: Verification,
    lines: usize,
    vk: Option<ed25519_dalek::VerifyingKey>,
    /// The device key named by the newest signed entry.
    key_id: Option<String>,
}

impl Verifier {
    fn new(device_key: Option<&[u8; 32]>) -> Self {
        Self {
            v: Verification::empty(),
            lines: 0,
            vk: device_key.and_then(|k| ed25519_dalek::VerifyingKey::from_bytes(k).ok()),
            key_id: None,
        }
    }

    /// Checks the next line; nothing after the first problem.
    fn line(&mut self, line: &[u8]) {
        self.lines += 1;
        if self.v.problem.is_none()
            && let Err(why) = self.entry(line)
        {
            self.v.problem = Some(format!("line {}: {why}", self.lines));
        }
    }

    fn entry(&mut self, line: &[u8]) -> Result<(), &'static str> {
        let v = &mut self.v;
        let at = line.iter().position(|b| *b == b' ').ok_or("no hash")?;
        let (hash, json) = (&line[..at], &line[at + 1..]);
        let want = chain_hash(&v.head, json);
        if want.as_bytes() != hash {
            return Err("hash does not match (entry changed, inserted or removed)");
        }
        let e: Entry = serde_json::from_slice(json).map_err(|_| "entry does not parse")?;
        if e.seq != v.last_seq + 1 {
            return Err("sequence gap");
        }
        let rotate = e.kind == ROTATE;
        if rotate || e.kind == "checkpoint" {
            if let Some(vk) = &self.vk {
                // A checkpoint signs the head before it, a `rotate` entry the end of the file
                // before this one.
                let before = (!rotate).then_some((v.last_seq, v.head.as_str()));
                signed_head_ok(&e.data, before, vk).ok_or(if rotate {
                    "rotate signature does not verify"
                } else {
                    "checkpoint signature does not verify"
                })?;
                v.checkpoints_ok += u64::from(!rotate);
            }
            self.key_id = e.data["device_key_id"].as_str().map(str::to_owned);
        }
        v.entries += 1;
        v.last_seq = e.seq;
        v.head = want;
        Ok(())
    }
}

/// The signature in a signed entry's data, over the head it names; that head has to be
/// `head` if one is given.
fn signed_head_ok(
    data: &Value,
    head: Option<(u64, &str)>,
    vk: &ed25519_dalek::VerifyingKey,
) -> Option<()> {
    let named = (data["head_seq"].as_u64()?, data["head"].as_str()?);
    head.is_none_or(|h| h == named).then_some(())?;
    let sig: [u8; 64] = unb64u(data["sig"].as_str()?)?.try_into().ok()?;
    vk.verify_strict(
        &checkpoint_message(named.0, named.1),
        &ed25519_dalek::Signature::from_bytes(&sig),
    )
    .ok()
}

/// What [`check`] found.
#[derive(Default)]
struct Checked {
    v: Verification,
    /// Bytes up to the end of the last whole line.
    len: u64,
    key_id: Option<String>,
}

/// Checks the log `file` one line at a time, with one buffer: the file is never in memory as
/// a whole. Bytes that are not UTF-8 are a problem like any other, not an error. `partial`:
/// a last line without its end counts as a line.
fn check(file: &File, device_key: Option<&[u8; 32]>, partial: bool) -> io::Result<Checked> {
    let mut r = BufReader::new(file);
    let mut c = Verifier::new(device_key);
    let mut line = Vec::new();
    let mut len = 0;
    loop {
        line.clear();
        let n = r.read_until(b'\n', &mut line)?;
        let whole = line.last() == Some(&b'\n');
        if whole {
            line.pop();
            len += n as u64;
        }
        if n == 0 || !(whole || partial) {
            break;
        }
        c.line(&line);
    }
    Ok(Checked {
        v: c.v,
        len,
        key_id: c.key_id,
    })
}

/// Verifies a log's lines: every hash, consecutive sequence numbers and, if a device public key
/// is given, every checkpoint signature.
pub fn verify_lines<'a>(
    lines: impl Iterator<Item = &'a str>,
    device_key: Option<&[u8; 32]>,
) -> Verification {
    let mut c = Verifier::new(device_key);
    lines.for_each(|l| c.line(l.as_bytes()));
    c.v
}

/// [`verify_lines`] over a file. A partial last line (power cut mid-write) is reported.
pub fn verify_file(path: &Path, device_key: Option<&[u8; 32]>) -> io::Result<Verification> {
    Ok(check(&File::open(path)?, device_key, true)?.v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_checkpoints_and_tampering() {
        let dir = std::env::temp_dir().join(format!("act-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("activity.jsonl");
        let _ = std::fs::remove_file(&p);
        let key = DeviceKey::generate();
        let (mut log, v) = ActivityLog::open(&p);
        assert!(v.ok());
        log.append(
            "2026-12-18T09:00:00Z",
            true,
            None,
            "boot",
            "recorderd",
            serde_json::json!({}),
        )
        .unwrap();
        log.append(
            "2026-12-18T09:00:01Z",
            true,
            Some("2026-12-18T09:00:01Z".into()),
            "delete",
            "camweb:0011223344556677",
            serde_json::json!({"path": "Normal/Front/NO20261218-090000-000001F.mp4"}),
        )
        .unwrap();
        log.checkpoint("2026-12-18T09:00:02Z", true, &key).unwrap();
        drop(log);
        let pk = key.public_key();
        let v = verify_file(&p, Some(&pk)).unwrap();
        assert!(v.ok(), "{v:?}");
        assert_eq!((v.entries, v.checkpoints_ok), (3, 1));

        // Reopen and continue the chain.
        let (mut log, v2) = ActivityLog::open(&p);
        assert_eq!(v2.head, v.head);
        log.append(
            "2026-12-18T09:00:03Z",
            true,
            None,
            "settings",
            "camweb:0011223344556677",
            serde_json::json!({"changed": {"audio": [true, false]}}),
        )
        .unwrap();
        drop(log);
        assert!(verify_file(&p, Some(&pk)).unwrap().ok());

        let text = std::fs::read_to_string(&p).unwrap();
        // Edit one field of entry 2.
        let edited = text.replace("NO20261218-090000-000001F", "NO20261218-090000-000002F");
        let v = verify_lines(edited.lines(), Some(&pk));
        assert_eq!(
            v.problem.as_deref(),
            Some("line 2: hash does not match (entry changed, inserted or removed)")
        );
        // Remove entry 2.
        let lines: Vec<&str> = text.lines().collect();
        let removed: Vec<&str> = [lines[0], lines[2], lines[3]].to_vec();
        assert!(!verify_lines(removed.into_iter(), Some(&pk)).ok());
        // A checkpoint signed by another key.
        let other = DeviceKey::generate().public_key();
        assert!(
            verify_lines(text.lines(), Some(&other))
                .problem
                .unwrap()
                .contains("checkpoint")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    const AT: &str = "2026-12-18T09:00:00Z";

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("act-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn add(log: &mut ActivityLog, n: usize) {
        for i in 0..n {
            log.append(
                AT,
                true,
                None,
                "delete",
                "recorderd",
                serde_json::json!({"i": i}),
            )
            .unwrap();
        }
    }

    #[test]
    fn a_long_log_becomes_the_old_file_and_both_verify() {
        let d = dir("rotate");
        let p = d.join("activity.jsonl");
        let old = d.join(OLD_FILE);
        std::fs::write(&old, "from before").unwrap();
        let key = DeviceKey::generate();
        let pk = key.public_key();
        let (mut log, _) = ActivityLog::open(&p);
        add(&mut log, 10);
        assert!(!log.rotate_if_due(AT, true, &key).unwrap(), "short");
        let long = serde_json::json!({"x": "a".repeat(4000)});
        while log.len <= ROTATE_BYTES {
            log.append(AT, true, None, "delete", "recorderd", long.clone())
                .unwrap();
        }
        let (seq, head) = (log.head().0, log.head().1.to_owned());
        assert!(log.rotate_if_due(AT, true, &key).unwrap());
        add(&mut log, 3);
        log.checkpoint(AT, true, &key).unwrap();
        drop(log);
        // The old file is whole, the new one starts with its end, signed.
        let v = verify_file(&old, Some(&pk)).unwrap();
        assert!(v.ok(), "{v:?}");
        assert_eq!((v.last_seq, &v.head), (seq, &head));
        let v = verify_file(&p, Some(&pk)).unwrap();
        assert!(v.ok(), "{v:?}");
        assert_eq!((v.entries, v.checkpoints_ok), (5, 1));
        let text = std::fs::read_to_string(&p).unwrap();
        let first: Entry = serde_json::from_str(&text.lines().next().unwrap()[65..]).unwrap();
        assert_eq!((first.kind.as_str(), first.seq), (ROTATE, 1));
        assert_eq!(first.data["head"], head.as_str());
        let other = DeviceKey::generate().public_key();
        let v = verify_file(&p, Some(&other)).unwrap();
        assert_eq!(
            v.problem.as_deref(),
            Some("line 1: rotate signature does not verify")
        );
        // Opened again it goes on, and is not rotated again.
        let (mut log, v) = ActivityLog::open(&p);
        assert!(v.ok(), "{v:?}");
        assert!(!log.rotate_if_due(AT, true, &key).unwrap());
        add(&mut log, 1);
        assert!(verify_file(&p, Some(&pk)).unwrap().ok());
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().collect();
        assert_eq!(names.len(), 2, "{names:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn another_device_key_starts_another_file() {
        let d = dir("rekey");
        let p = d.join("activity.jsonl");
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        let (mut log, _) = ActivityLog::open(&p);
        add(&mut log, 1);
        // Nothing signed yet: any key may go on with it.
        assert!(!log.rotate_if_due(AT, true, &b).unwrap());
        log.checkpoint(AT, true, &a).unwrap();
        drop(log);
        let (mut log, _) = ActivityLog::open(&p);
        assert!(!log.rotate_if_due(AT, true, &a).unwrap());
        assert!(log.rotate_if_due(AT, true, &b).unwrap());
        log.checkpoint(AT, true, &b).unwrap();
        assert!(!log.rotate_if_due(AT, true, &b).unwrap());
        drop(log);
        let v = verify_file(&p, Some(&b.public_key())).unwrap();
        assert!(v.ok(), "{v:?}");
        let v = verify_file(&d.join(OLD_FILE), Some(&a.public_key())).unwrap();
        assert!(v.ok(), "{v:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn damage_is_a_problem_and_never_an_error() {
        let d = dir("damage");
        let p = d.join("activity.jsonl");
        let (mut log, _) = ActivityLog::open(&p);
        add(&mut log, 3);
        drop(log);
        // One byte that is not UTF-8, in the second line.
        let mut bytes = std::fs::read(&p).unwrap();
        let second = bytes.iter().position(|b| *b == b'\n').unwrap() + 100;
        bytes[second] = 0xff;
        std::fs::write(&p, &bytes).unwrap();
        let v = verify_file(&p, None).unwrap();
        assert!(v.problem.unwrap().starts_with("line 2: hash"));
        let (mut log, v) = ActivityLog::open(&p);
        assert_eq!((v.last_seq, v.ok()), (1, false));
        add(&mut log, 1);
        drop(log);
        assert!(
            std::fs::read(&p).unwrap().starts_with(&bytes),
            "nothing lost"
        );

        // No file at all to be read there: moved aside, and a new log is started.
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir(&p).unwrap();
        let (mut log, v) = ActivityLog::open(&p);
        assert!(v.problem.unwrap().contains("moved to activity.bad.jsonl"));
        add(&mut log, 1);
        assert!(verify_file(&p, None).unwrap().ok());
        assert!(d.join(BAD_FILE).is_dir());

        // Nowhere to write: no log, and an error for each entry.
        let (mut log, v) = ActivityLog::open(&d.join("nowhere/activity.jsonl"));
        assert!(!v.ok());
        assert!(
            log.append(AT, true, None, "boot", "recorderd", Value::Null)
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
