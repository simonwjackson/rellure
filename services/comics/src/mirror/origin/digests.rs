//! Digests of local originals, kept across restarts so an index does not
//! re-hash a library.
//!
//! Size and modification time do not prove that the bytes are unchanged: a
//! writer can keep the size and set the old mtime back. A stored digest is
//! therefore keyed by a [`Stamp`] that also holds the device, the inode and
//! the status-change time (ctime). Every write and every mtime change sets
//! ctime to the current clock, and no unprivileged call can set it back.
//!
//! A clock tick can hold two writes, so a digest is stored only when the
//! file's ctime is at least [`SETTLED`] older than the moment hashing began.
//! A later write in that tick would otherwise leave the stamp unchanged.
use crate::ingest::space::Room;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{Read, Seek};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How old a file's last change must be before its digest is stored.
pub const SETTLED: Duration = Duration::from_secs(2);

/// What must stay equal for a stored digest to describe a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stamp {
    pub generation: String,
    pub device: u64,
    pub inode: u64,
    pub changed_secs: i64,
    pub changed_nanos: i64,
}

impl Stamp {
    pub fn read(metadata: &Metadata) -> Result<Self> {
        Ok(Self {
            generation: crate::ingest::metadata_generation(metadata)?,
            device: metadata.dev(),
            inode: metadata.ino(),
            changed_secs: metadata.ctime(),
            changed_nanos: metadata.ctime_nsec(),
        })
    }

    fn changed(&self) -> Option<SystemTime> {
        let secs = u64::try_from(self.changed_secs).ok()?;
        let nanos = u32::try_from(self.changed_nanos).ok()?;
        UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
    }

    /// True when no write can share a clock tick with `hashing_began`.
    fn settled_before(&self, hashing_began: SystemTime) -> bool {
        self.changed()
            .and_then(|changed| changed.checked_add(SETTLED))
            .is_some_and(|settled| settled <= hashing_began)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Known {
    stamp: Stamp,
    digest: String,
}

pub struct Digests {
    path: PathBuf,
    known: Mutex<HashMap<String, Known>>,
    /// Digests are known in memory that the file does not hold yet: a write
    /// was skipped for lack of room. Reads reuse them meanwhile.
    unsaved: AtomicBool,
}

impl Digests {
    /// Load `path`. A file in an older format loads as empty, so every
    /// original is hashed once more.
    pub fn load(path: PathBuf) -> Self {
        let known = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            known: Mutex::new(known),
            unsaved: AtomicBool::new(false),
        }
    }

    /// The stored digest of `id`, only when its stamp still matches.
    pub fn get(&self, id: &str, stamp: &Stamp) -> Option<String> {
        self.known
            .lock()
            .unwrap()
            .get(id)
            .filter(|known| known.stamp == *stamp)
            .map(|known| known.digest.clone())
    }

    /// Store a digest whose file was stamped `stamp` both before and after
    /// hashing. A file changed too recently is not stored, and any older
    /// digest of `id` is dropped. Returns whether the digest was stored.
    pub fn record(
        &self,
        id: &str,
        stamp: Stamp,
        digest: &str,
        hashing_began: SystemTime,
    ) -> Result<bool> {
        self.record_within(id, stamp, digest, hashing_began, &Room::unlimited())
    }

    /// As `record`, writing the file only when `room` grants it. The
    /// digests are a cache: without room the file is not written; the digest
    /// is reused from memory and `save_pending` writes it once there is room.
    pub fn record_within(
        &self,
        id: &str,
        stamp: Stamp,
        digest: &str,
        hashing_began: SystemTime,
        room: &Room,
    ) -> Result<bool> {
        let settled = stamp.settled_before(hashing_began);
        let snapshot = {
            let mut known = self.known.lock().unwrap();
            let changed = if settled {
                let known_now = Known {
                    stamp,
                    digest: digest.to_owned(),
                };
                known.insert(id.to_owned(), known_now);
                true
            } else {
                known.remove(id).is_some()
            };
            if !changed {
                return Ok(false);
            }
            known.clone()
        };
        if !self.save_within(&snapshot, room)? {
            return Ok(false);
        }
        Ok(settled)
    }

    /// Write digests that a skipped write left in memory only, when `room`
    /// grants it. True when the file was written.
    pub fn save_pending(&self, room: &Room) -> Result<bool> {
        if !self.unsaved.load(Ordering::Acquire) {
            return Ok(false);
        }
        let snapshot = self.known.lock().unwrap().clone();
        self.save_within(&snapshot, room)
    }

    /// True while a digest waits for a write that had no room.
    pub fn pending(&self) -> bool {
        self.unsaved.load(Ordering::Acquire)
    }

    fn save_within(&self, snapshot: &HashMap<String, Known>, room: &Room) -> Result<bool> {
        let bytes = serde_json::to_vec_pretty(snapshot)?;
        // The whole new file beside the old one, and every folder the first
        // write creates.
        let missing = self.path.parent().map_or(0, |dir| {
            dir.ancestors().take_while(|a| !a.exists()).count() as u64
        });
        let footprint = crate::ingest::space::Footprint::file(bytes.len() as u64).and_dirs(missing);
        let Ok(_promise) = room.claim_footprint(footprint) else {
            self.unsaved.store(true, Ordering::Release);
            return Ok(false);
        };
        self.unsaved.store(false, Ordering::Release);
        if let Err(error) = crate::storage::write_json_atomically(&self.path, snapshot) {
            self.unsaved.store(true, Ordering::Release);
            return Err(error);
        }
        Ok(true)
    }
}

/// The blake3 digest of every byte of `file`, read from its start.
pub fn hash(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
#[path = "digests_tests.rs"]
mod tests;
