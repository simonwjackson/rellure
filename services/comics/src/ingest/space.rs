//! Free space that cache writes must leave on the cache's file system.
//!
//! Every writer that must keep the reserve (a mirror transfer, a candidate
//! activation) first takes a [`Promise`] for the bytes it writes next. The
//! promises of one cache root live in one ledger for the whole process, so
//! a transfer and an activation that run together cannot both count the
//! same free space. A promise is granted only when the measured free space,
//! less every promise still held, less the reserve, covers it. Measuring and
//! granting happen under one lock. A promise is released after its bytes
//! are written; while both count, the check errs on the safe side.
//!
//! A promise is a [`Footprint`]: every file a step writes, rounded up to
//! whole blocks, plus one block per file and per new folder for its inode,
//! directory entry and journal. A step that replaces a file through a
//! temporary copy (a JSON pointer, the catalog) promises the whole new
//! file, since old and new exist together until the rename.
use super::scratch::no_room;
use anyhow::{anyhow, Context, Result};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Free space a mirror transfer or a candidate activation leaves on the
/// cache's file system unless configured otherwise.
pub const DEFAULT_RESERVE_BYTES: u64 = 1 << 30;

/// Bytes promised to writes in progress, by canonical cache root. One
/// process serves one cache root (see `crate::instance_lock`); tests give
/// every cache its own key.
static PROMISED: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// The block size the footprint assumes. The cache's file systems (ext4,
/// btrfs, xfs) allocate 4 KiB blocks.
pub const BLOCK: u64 = 4096;

/// What one step adds to the disk, conservatively.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Footprint(u64);

impl Footprint {
    /// One file of `len` bytes.
    pub fn file(len: u64) -> Self {
        Self::default().and_file(len)
    }

    /// Add one file of `len` bytes: its whole blocks and one more.
    pub fn and_file(self, len: u64) -> Self {
        let blocks = len.div_ceil(BLOCK).saturating_add(1);
        Self(self.0.saturating_add(blocks.saturating_mul(BLOCK)))
    }

    /// Add `count` new folders.
    pub fn and_dirs(self, count: u64) -> Self {
        Self(self.0.saturating_add(count.saturating_mul(BLOCK)))
    }

    /// Add another footprint.
    pub fn and(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    /// Bytes of disk the step may take.
    pub fn bytes(self) -> u64 {
        self.0
    }

    /// The longest file whose footprint fits in `bytes`.
    fn longest_file_within(bytes: u64) -> u64 {
        (bytes / BLOCK).saturating_sub(1).saturating_mul(BLOCK)
    }
}

fn ledger() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, u64>> {
    PROMISED.lock().unwrap_or_else(|e| e.into_inner())
}

/// How free space on the cache's file system is measured.
#[derive(Clone, Debug, Default)]
pub enum DiskSpace {
    /// What the file system reports as available to this process.
    #[default]
    Filesystem,
    /// The cache root holds a file system of this many bytes of its own:
    /// free space is this size less every file under the root, and never
    /// more than the real file system reports. A small quota reproduces a
    /// full disk without filling one.
    Quota(u64),
}

impl DiskSpace {
    /// Bytes that can still be written under `root`.
    pub fn free(&self, root: &Path) -> Result<u64> {
        std::fs::create_dir_all(root)?;
        let available = fs2::available_space(root)
            .with_context(|| format!("measure free space at {}", root.display()))?;
        Ok(match self {
            Self::Filesystem => available,
            Self::Quota(bytes) => bytes.saturating_sub(used(root)?).min(available),
        })
    }
}

/// Free space that writes must leave, and how it is measured.
#[derive(Clone, Debug)]
pub struct Reserve {
    pub bytes: u64,
    pub space: DiskSpace,
}

impl Default for Reserve {
    fn default() -> Self {
        Self {
            bytes: DEFAULT_RESERVE_BYTES,
            space: DiskSpace::Filesystem,
        }
    }
}

/// Walks before a quota measurement gives up on a tree that keeps changing.
const STILL_WALKS: usize = 64;

/// One folder's entries as the walk read them: sorted names, each with
/// the inode its directory entry named.
type Listing = (PathBuf, Vec<(OsString, u64)>);

/// Bytes of every file under `root`, each inode once, from a complete walk
/// during which no folder changed. A file renamed while the walk runs is
/// counted once if both names are seen (a partial into staging). A rename
/// from a folder not yet listed into one already listed (a resumed partial
/// published into `items`, an EPUB staging folder moved into
/// `publications`), or a same-name replacement (a repaired publication
/// folder), changes a listed folder's names or inodes, so the walk is
/// repeated instead of missing the file. A name that cannot be read, even
/// for a moment, makes the walk incomplete and it is repeated too: nothing
/// is counted as empty because it could not be seen. No lock is taken:
/// writers never wait for a measurement.
fn used(root: &Path) -> Result<u64> {
    for _ in 0..STILL_WALKS {
        let mut walk = Walk::default();
        walked(root);
        if walk.visit(root).is_err() {
            continue;
        }
        if walk
            .listed
            .iter()
            .all(|(dir, entries)| entries_of(dir).ok().as_ref() == Some(entries))
        {
            return Ok(walk.bytes);
        }
    }
    Err(anyhow!(
        "{} kept changing while its quota was measured",
        root.display()
    ))
}

#[derive(Default)]
struct Walk {
    seen: HashSet<(u64, u64)>,
    listed: Vec<Listing>,
    bytes: u64,
}

impl Walk {
    /// Sorted pre-order, without following links. Any folder, entry or name
    /// that cannot be read ends the walk as incomplete.
    fn visit(&mut self, dir: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let entries = entries_of(dir)?;
        self.listed.push((dir.to_path_buf(), entries.clone()));
        for (name, _) in entries {
            let path = dir.join(&name);
            walked(&path);
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                self.visit(&path)?;
            } else if metadata.is_file() && self.seen.insert((metadata.dev(), metadata.ino())) {
                self.bytes += metadata.len();
            }
        }
        Ok(())
    }
}

/// A folder's entries, sorted. The inode comes from the directory entry,
/// so two reads of one folder compare like with like.
fn entries_of(dir: &Path) -> std::io::Result<Vec<(OsString, u64)>> {
    use std::os::unix::fs::DirEntryExt;
    let mut entries = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| (entry.file_name(), entry.ino())))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

#[cfg(test)]
type WalkHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test seam: called with each path the quota walk has just passed, in
    /// walk order, on the measuring thread.
    static WALKED: std::cell::RefCell<Option<WalkHook>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn on_walk(hook: Option<WalkHook>) {
    WALKED.with(|walked| *walked.borrow_mut() = hook);
}

fn walked(_path: &Path) {
    #[cfg(test)]
    WALKED.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(_path)
        }
    });
}

/// The ledger key of a cache root: its canonical path, so two spellings of
/// one folder share their promises.
fn key(root: &Path) -> PathBuf {
    let _ = std::fs::create_dir_all(root);
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// Bytes promised to one write in progress. Dropping it releases them.
#[derive(Debug)]
pub struct Promise {
    key: Option<PathBuf>,
    bytes: u64,
}

impl Promise {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Promise {
    fn drop(&mut self) {
        let Some(key) = &self.key else {
            return;
        };
        let mut promised = ledger();
        if let Some(total) = promised.get_mut(key) {
            *total = total.saturating_sub(self.bytes);
            if *total == 0 {
                promised.remove(key);
            }
        }
    }
}

/// Free space above the reserve that no promise holds yet. Call with the
/// ledger locked.
fn unpromised(promised: &BTreeMap<PathBuf, u64>, key: &Path, reserve: &Reserve) -> Result<u64> {
    let held = promised.get(key).copied().unwrap_or(0);
    Ok(reserve
        .space
        .free(key)?
        .saturating_sub(reserve.bytes)
        .saturating_sub(held))
}

/// Promise between `least` and `most` bytes under `key`, as many as fit,
/// or `None` when not even `least` fit.
fn promise_between(
    key: &Path,
    least: u64,
    most: u64,
    reserve: &Reserve,
) -> Result<Option<Promise>> {
    let mut promised = ledger();
    let fits = unpromised(&promised, key, reserve)?;
    if fits < least {
        return Ok(None);
    }
    let bytes = most.min(fits);
    *promised.entry(key.to_path_buf()).or_default() += bytes;
    Ok(Some(Promise {
        key: Some(key.to_path_buf()),
        bytes,
    }))
}

/// Promise what the caller writes under `root` next, or `None` when it
/// would leave less than `reserve` free beside every other promise.
pub fn promise(root: &Path, footprint: Footprint, reserve: &Reserve) -> Result<Option<Promise>> {
    let bytes = footprint.bytes();
    promise_between(&key(root), bytes, bytes, reserve)
}

/// The free space one ingest or compile may take, write by write.
pub struct Room {
    limit: Option<Limit>,
}

struct Limit {
    key: PathBuf,
    reserve: Reserve,
}

impl Room {
    /// No reserve: every write may go ahead.
    pub fn unlimited() -> Self {
        Self { limit: None }
    }

    /// Writes under `root` must leave `reserve` free; `None` is unlimited.
    pub fn keeping(root: &Path, reserve: Option<&Reserve>) -> Self {
        Self {
            limit: reserve.map(|reserve| Limit {
                key: key(root),
                reserve: reserve.clone(),
            }),
        }
    }

    /// Bytes that one more write could take now.
    pub fn allowance(&self) -> Result<u64> {
        match &self.limit {
            None => Ok(u64::MAX),
            Some(limit) => unpromised(&ledger(), &limit.key, &limit.reserve),
        }
    }

    /// Promise one file of `bytes` that the caller writes next, or refuse
    /// it when it would leave less than the reserve free. Keep the promise
    /// until the write ends.
    pub fn claim(&self, bytes: u64) -> Result<Promise> {
        self.claim_footprint(Footprint::file(bytes))
    }

    /// As `claim`, for a step that writes several files or folders.
    pub fn claim_footprint(&self, footprint: Footprint) -> Result<Promise> {
        let bytes = footprint.bytes();
        self.claim_between(bytes, bytes)
    }

    /// Promise room for one file of at most `most` bytes, as long as fits,
    /// for a write whose size is not known in advance. Returns the promise
    /// and the longest file it covers; the caller keeps the write inside
    /// that length. Refused when not even one block fits.
    pub fn claim_file_up_to(&self, most: u64) -> Result<(Promise, u64)> {
        let promise =
            self.claim_between(Footprint::file(1).bytes(), Footprint::file(most).bytes())?;
        let longest = Footprint::longest_file_within(promise.bytes()).min(most);
        Ok((promise, longest))
    }

    /// Create `dir` and its missing parents, after promising one block for
    /// each folder it creates. Refused, with nothing created, when that
    /// does not fit. An existing folder needs no promise.
    pub fn create_dir_all(&self, dir: &Path) -> Result<()> {
        let missing = dir.ancestors().take_while(|a| !a.exists()).count() as u64;
        if missing == 0 {
            return Ok(());
        }
        let _promise = self.claim_footprint(Footprint::default().and_dirs(missing))?;
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))
    }

    /// Create an empty file in an existing folder, after promising its
    /// inode block. Its contents are claimed write by write.
    pub fn create_file(&self, path: &Path) -> Result<std::fs::File> {
        let _promise = self.claim_footprint(Footprint::file(0))?;
        std::fs::File::create(path).with_context(|| format!("create {}", path.display()))
    }

    fn claim_between(&self, least: u64, most: u64) -> Result<Promise> {
        let Some(limit) = &self.limit else {
            return Ok(Promise {
                key: None,
                bytes: most,
            });
        };
        promise_between(&limit.key, least, most, &limit.reserve)?.ok_or_else(|| {
            no_room(format!(
                "writing {least} bytes would leave less than the {} byte free space reserve",
                limit.reserve.bytes
            ))
        })
    }
}

#[cfg(test)]
#[path = "space_tests.rs"]
mod tests;
