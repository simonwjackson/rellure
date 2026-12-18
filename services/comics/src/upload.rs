//! Files a member adds to this library (`comics_rpc::upload`).
//!
//! The bytes stream into a hidden part file in the comics root, hashed as
//! they arrive. Only a complete file is judged: by its contents, then
//! against every file of the same size under the roots. A kept file is
//! renamed into place under a name no other file has; anything else is
//! deleted. The scanner skips hidden files, so it never sees a part file.
mod kind;
mod place;

use crate::ingest::space::{self, Footprint, Reserve};
use comics_rpc::upload::{UploadOutcome, UploadRequest, UploadSkip, MAX_UPLOAD};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

pub use kind::{classify, Kind};

/// How long the stream may stay silent before the upload is dropped.
pub const IDLE: Duration = Duration::from_secs(30);
const CHUNK: usize = 256 * 1024;

/// The library's roots, comics root first, then its EPUB roots.
#[derive(Clone, Debug)]
pub struct Uploads {
    roots: Vec<PathBuf>,
    reserve: Reserve,
}

impl Uploads {
    pub fn new(locations: &[String], reserve: Reserve) -> Self {
        Self {
            roots: locations.iter().map(PathBuf::from).collect(),
            reserve,
        }
    }

    /// Read `request.size` bytes from `body` and keep them if they are a
    /// new comic or book. Err when the body ends early, stalls for
    /// [`IDLE`] or cannot be stored: nothing is kept and no answer is due.
    pub async fn receive<R: AsyncRead + Unpin>(
        &self,
        request: &UploadRequest,
        body: R,
    ) -> io::Result<UploadOutcome> {
        let skipped = |reason| Ok(UploadOutcome::Skipped { reason });
        let Some(staging) = self.roots.first().cloned() else {
            return skipped(UploadSkip::Failed);
        };
        if request.size > MAX_UPLOAD {
            return skipped(UploadSkip::TooLarge);
        }
        if request.size == 0 {
            return skipped(UploadSkip::Unsupported);
        }
        let footprint = Footprint::file(request.size);
        let Some(promise) =
            space::promise(&staging, footprint, &self.reserve).map_err(io::Error::other)?
        else {
            return skipped(UploadSkip::NoSpace);
        };
        let part = part_in(&staging)?;
        let digest = match receive_body(body, part.reopen()?, request.size).await {
            Err(error) if error.kind() == io::ErrorKind::StorageFull => {
                return skipped(UploadSkip::NoSpace)
            }
            result => result?,
        };
        let uploads = self.clone();
        let name = request.name.clone();
        let size = request.size;
        let outcome = tokio::task::spawn_blocking(move || {
            let _promise = promise;
            uploads.settle(part, &name, size, &digest)
        })
        .await
        .map_err(io::Error::other)?;
        Ok(outcome)
    }

    /// Judge a complete part file and keep it, or let it be deleted.
    fn settle(
        &self,
        part: NamedTempFile,
        asked: &str,
        size: u64,
        digest: &blake3::Hash,
    ) -> UploadOutcome {
        let kind = match classify(part.path()) {
            Ok(kind) => kind,
            Err(reason) => return UploadOutcome::Skipped { reason },
        };
        match place::duplicate(&self.roots, size, digest) {
            Ok(true) => {
                return UploadOutcome::Skipped {
                    reason: UploadSkip::Duplicate,
                }
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, "could not check an upload against the library");
                return failed();
            }
        }
        let folder = self.folder(kind);
        if part.path().parent() != Some(folder) {
            // A second copy exists while it moves to another file system.
            let room = space::promise(folder, Footprint::file(size), &self.reserve);
            if !matches!(room, Ok(Some(_))) {
                return UploadOutcome::Skipped {
                    reason: UploadSkip::NoSpace,
                };
            }
        }
        match place::persist(part, folder, &place::stem(asked), kind.extension()) {
            Ok(name) => UploadOutcome::Added { name },
            Err(error) if error.kind() == io::ErrorKind::StorageFull => UploadOutcome::Skipped {
                reason: UploadSkip::NoSpace,
            },
            Err(error) => {
                tracing::warn!(%error, "could not store an upload");
                failed()
            }
        }
    }

    fn folder(&self, kind: Kind) -> &Path {
        let books = match kind.is_book() {
            true => self.roots.get(1),
            false => None,
        };
        books.unwrap_or(&self.roots[0])
    }
}

fn failed() -> UploadOutcome {
    UploadOutcome::Skipped {
        reason: UploadSkip::Failed,
    }
}

/// A new hidden part file in `folder`, deleted unless it is persisted.
pub(crate) fn part_in(folder: &Path) -> io::Result<NamedTempFile> {
    tempfile::Builder::new()
        .prefix(".rellure-upload-")
        .suffix(".part")
        .tempfile_in(folder)
}

/// Copy exactly `size` bytes into `file`, hashing them, and flush them to
/// disk. A body that ends early or goes silent for [`IDLE`] fails.
async fn receive_body<R: AsyncRead + Unpin>(
    mut body: R,
    file: std::fs::File,
    size: u64,
) -> io::Result<blake3::Hash> {
    let mut file = tokio::fs::File::from_std(file);
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; CHUNK];
    let mut left = size;
    while left > 0 {
        let want = buffer
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = tokio::time::timeout(IDLE, body.read(&mut buffer[..want]))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).await?;
        left -= read as u64;
    }
    file.flush().await?;
    file.sync_all().await?;
    Ok(hasher.finalize())
}
