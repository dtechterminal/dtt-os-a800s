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
    /// `boot`, `stop`, `checkpoint`, `delete`, `format`, `settings`, `protect`, `not_event`,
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

/// The writer.
pub struct ActivityLog {
    path: PathBuf,
    file: File,
    head: String,
    seq: u64,
    since_checkpoint: u64,
}

impl ActivityLog {
    /// Opens (or creates) the log and checks the whole chain. A broken chain is not repaired:
    /// it is reported and a new chain segment is not started over it; the caller logs the
    /// failure and continues appending to the existing head, so the break stays visible.
    pub fn open(path: &Path) -> io::Result<(Self, Verification)> {
        // A power cut can leave a partial last line: drop it (it was never acknowledged).
        if let Ok(bytes) = std::fs::read(path)
            && !bytes.is_empty()
            && bytes.last() != Some(&b'\n')
        {
            let keep = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(keep as u64)?;
            f.sync_all()?;
        }
        let v = if path.exists() {
            verify_file(path, None)?
        } else {
            Verification::empty()
        };
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok((
            Self {
                path: path.to_owned(),
                file,
                head: v.head.clone(),
                seq: v.last_seq,
                since_checkpoint: 0,
            },
            v,
        ))
    }

    /// Path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Head hash and sequence.
    pub fn head(&self) -> (u64, &str) {
        (self.seq, &self.head)
    }

    /// Appends one entry and syncs it. Returns its hash.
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
        let json = serde_json::to_vec(&e).map_err(io::Error::other)?;
        let hash = chain_hash(&self.head, &json);
        let mut line = Vec::with_capacity(json.len() + 66);
        line.extend_from_slice(hash.as_bytes());
        line.push(b' ');
        line.extend_from_slice(&json);
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()?;
        self.seq = e.seq;
        self.head = hash.clone();
        self.since_checkpoint += 1;
        Ok(hash)
    }

    /// Appends a signed checkpoint over the current head.
    pub fn checkpoint(
        &mut self,
        at: &str,
        time_valid: bool,
        key: &DeviceKey,
    ) -> io::Result<String> {
        let sig = key.sign(&checkpoint_message(self.seq, &self.head));
        let data = serde_json::json!({
            "head_seq": self.seq,
            "head": self.head,
            "device_key_id": key.key_id(),
            "sig": b64u(&sig),
        });
        let h = self.append(at, time_valid, None, "checkpoint", "recorderd", data)?;
        self.since_checkpoint = 0;
        Ok(h)
    }

    /// Whether a periodic checkpoint is due.
    pub fn checkpoint_due(&self) -> bool {
        self.since_checkpoint >= CHECKPOINT_EVERY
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

impl Verification {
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

/// Verifies a log's lines: every hash, consecutive sequence numbers and, if a device public key
/// is given, every checkpoint signature.
pub fn verify_lines<'a>(
    lines: impl Iterator<Item = &'a str>,
    device_key: Option<&[u8; 32]>,
) -> Verification {
    let mut v = Verification::empty();
    let vk = device_key.and_then(|k| ed25519_dalek::VerifyingKey::from_bytes(k).ok());
    for (n, line) in lines.enumerate() {
        let lineno = n + 1;
        let fail = |mut v: Verification, why: &str| {
            v.problem = Some(format!("line {lineno}: {why}"));
            v
        };
        let Some((hash, json)) = line.split_once(' ') else {
            return fail(v, "no hash");
        };
        if chain_hash(&v.head, json.as_bytes()) != hash {
            return fail(
                v,
                "hash does not match (entry changed, inserted or removed)",
            );
        }
        let Ok(e) = serde_json::from_str::<Entry>(json) else {
            return fail(v, "entry does not parse");
        };
        if e.seq != v.last_seq + 1 {
            return fail(v, "sequence gap");
        }
        if e.kind == "checkpoint"
            && let Some(vk) = &vk
        {
            let ok = (|| {
                let seq = e.data.get("head_seq")?.as_u64()?;
                let head = e.data.get("head")?.as_str()?;
                let sig: [u8; 64] = unb64u(e.data.get("sig")?.as_str()?)?.try_into().ok()?;
                (seq == v.last_seq && head == v.head).then_some(())?;
                vk.verify_strict(
                    &checkpoint_message(seq, head),
                    &ed25519_dalek::Signature::from_bytes(&sig),
                )
                .ok()
            })();
            if ok.is_none() {
                return fail(v, "checkpoint signature does not verify");
            }
            v.checkpoints_ok += 1;
        }
        v.entries += 1;
        v.last_seq = e.seq;
        v.head = hash.to_owned();
    }
    v
}

/// [`verify_lines`] over a file. A partial last line (power cut mid-write) is reported.
pub fn verify_file(path: &Path, device_key: Option<&[u8; 32]>) -> io::Result<Verification> {
    let r = BufReader::new(File::open(path)?);
    let lines: Vec<String> = r.lines().collect::<Result<_, _>>()?;
    Ok(verify_lines(lines.iter().map(String::as_str), device_key))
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
        let (mut log, v) = ActivityLog::open(&p).unwrap();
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
        let (mut log, v2) = ActivityLog::open(&p).unwrap();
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
}
