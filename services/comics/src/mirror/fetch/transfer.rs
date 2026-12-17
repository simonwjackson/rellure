//! One item: fetch its bytes into the partial file within the turn's
//! budget, verify them, and publish them if the held version is still the
//! one the decision was made against.
use super::super::proof::{Proof, Proven};
use super::super::store::{resume_offset, Lease, Rejection};
use super::super::{Entry, PREFIX};
use super::{Config, Current, Mirror, Offer, Outcome};
use crate::ingest::space::{self, Promise, Reserve};
use anyhow::{bail, Result};
use reader_node::{NodeId, Stream};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant as Clock;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

/// What one member's turn may still use.
pub(super) struct Budget {
    bytes: u64,
    deadline: Instant,
}

impl Budget {
    pub(super) fn new(config: &Config) -> Self {
        Self {
            bytes: config.turn_bytes,
            deadline: Instant::now() + config.turn_time,
        }
    }

    pub(super) fn spent(&self) -> bool {
        self.bytes == 0 || Instant::now() >= self.deadline
    }
}

enum Fetched {
    Complete,
    /// The budget ended after some bytes arrived.
    Paused,
    /// The member no longer offers this version.
    Gone,
}

enum Activation {
    Published,
    /// Another version became the held one during the transfer.
    Superseded,
    Rejected(Rejection),
}

impl Mirror {
    pub(super) async fn transfer(
        &self,
        peer: NodeId,
        mut entry: Entry,
        expected: Current,
        budget: &mut Budget,
    ) -> Result<Outcome> {
        let proof = match self.proof(peer, &entry).await? {
            Proven::Valid(proof) => proof,
            Proven::Stranger | Proven::Missing => return Ok(Outcome::Refused),
            Proven::Invalid(reason) => {
                tracing::warn!(%peer, item = %entry.id, ?reason, "refused unproven mirror entry");
                let offer = Offer::new(peer, &entry);
                self.rejected.lock().unwrap().insert(offer, Clock::now());
                return Ok(Outcome::Rejected);
            }
        };
        // From here the digest is the origin's, so the partial name, the
        // rejection memory and the settled check all use it.
        entry.digest = Some(proof.digest.clone());
        // Active, waiting or refused: this exact version needs no bytes.
        if self.was_rejected(peer, &entry) || self.store.settled(&entry) {
            return Ok(Outcome::Skipped);
        }
        let offer = Offer::new(peer, &entry);
        let partial = self.store.partial_path(&entry);
        // One copy per item in this cache. Every blocking write and the
        // finalizer hold a clone of the lease and the promise, so a
        // cancelled transfer keeps the item until each operation it started
        // ends; a retry meanwhile skips the item.
        let Some(lease) = self.claims.lease(&entry.id, &partial) else {
            return Ok(Outcome::Skipped);
        };
        let lease = Arc::new(lease);
        // Partials of other versions stay resumable; only age and total
        // size remove them. Claimed partials stay and count.
        self.prune().await;
        loop {
            // An overlong partial is removed here; see `discard`.
            let offset = {
                let _held = self.claims.hold();
                resume_offset(&partial, &entry)?
            };
            // The rest of the payload and everything its publication writes,
            // held until the publication ends. Shared with activation: see
            // `crate::ingest::space`.
            let footprint = self.store.publication_footprint(&entry, &proof, offset);
            let reserve = Reserve {
                bytes: self.config.reserve_bytes,
                space: self.config.space.clone(),
            };
            let Some(room) = space::promise(&self.state.cache_root, footprint, &reserve)? else {
                tracing::warn!(item = %entry.id, bytes = entry.bytes, "no room to mirror item");
                return Ok(Outcome::Refused);
            };
            let keep = Keep {
                _lease: lease.clone(),
                _room: Arc::new(room),
            };
            match self
                .fetch(peer, &entry, &partial, offset, budget, &keep)
                .await?
            {
                Fetched::Complete => {}
                Fetched::Paused => return Ok(Outcome::Paused),
                Fetched::Gone => return Ok(Outcome::Refused),
            }
            let activation = self
                .activate(&entry, &partial, &proof, expected.clone(), keep)
                .await?;
            let rejection = match activation {
                Activation::Published => {
                    self.restarted.lock().unwrap().remove(&offer);
                    return Ok(Outcome::Copied);
                }
                Activation::Superseded => {
                    self.discard(&partial);
                    return Ok(Outcome::Skipped);
                }
                Activation::Rejected(rejection) => rejection,
            };
            self.discard(&partial);
            // Resumed bytes can come from a damaged partial; start once more
            // from zero before blaming the member.
            if rejection == Rejection::Digest
                && offset > 0
                && self
                    .restarted
                    .lock()
                    .unwrap()
                    .insert(offer.clone(), Clock::now())
            {
                tracing::info!(%peer, item = %entry.id, "resumed copy failed its digest; starting again");
                continue;
            }
            tracing::warn!(%peer, item = %entry.id, ?rejection, "discarded unverified copy");
            self.rejected.lock().unwrap().insert(offer, Clock::now());
            return Ok(Outcome::Rejected);
        }
    }

    async fn fetch(
        &self,
        peer: NodeId,
        entry: &Entry,
        partial: &Path,
        offset: u64,
        budget: &mut Budget,
        keep: &Keep,
    ) -> Result<Fetched> {
        if offset >= entry.bytes {
            return Ok(Fetched::Complete);
        }
        let need = entry.bytes - offset;
        let path = format!(
            "{PREFIX}original/{}?generation={}&offset={offset}",
            entry.id, entry.generation
        );
        match self.status(peer, &path).await? {
            (200, Some((stream, length))) => {
                // The prefix is of the signed version, whatever this holder
                // says; the digest checks it once complete.
                if length != need {
                    bail!("length {length} does not match the entry");
                }
                self.receive(stream, partial, length, budget, keep).await
            }
            // This holder cannot supply the version. Another holder can, so
            // the verified prefix of the exact version stays.
            (409 | 404, _) => Ok(Fetched::Gone),
            (status, _) => bail!("status {status}"),
        }
    }

    /// Append up to `length` bytes. An early end, a stall or the end of the
    /// turn keeps what arrived for the next attempt.
    async fn receive(
        &self,
        mut stream: Stream,
        partial: &Path,
        length: u64,
        budget: &mut Budget,
        keep: &Keep,
    ) -> Result<Fetched> {
        let mut file = Some(
            blocking(keep, {
                let partial = partial.to_path_buf();
                move || {
                    std::fs::create_dir_all(partial.parent().expect("partial folder"))?;
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&partial)
                }
            })
            .await??,
        );
        let mut buffer = Some(vec![0; 64 * 1024]);
        let mut remaining = length;
        // The first read may wait one full turn time even when the turn's
        // exchanges used it up, so every attempt can move bytes; a holder
        // that sends nothing by then counts as stalled.
        let first_read = Instant::now() + self.config.turn_time;
        let result = async {
            while remaining > 0 {
                let progressed = remaining < length;
                if progressed && budget.spent() {
                    return Ok(Fetched::Paused);
                }
                let allowed = if progressed {
                    budget.bytes
                } else {
                    budget.bytes.max(1)
                };
                let mut chunk = buffer.take().expect("buffer returned by the last write");
                let want = (chunk.len() as u64).min(remaining).min(allowed) as usize;
                let idle = Instant::now() + self.config.idle;
                let turn_end = if progressed {
                    budget.deadline
                } else {
                    budget.deadline.max(first_read)
                };
                let until = idle.min(turn_end);
                let read =
                    tokio::time::timeout_at(until, stream.recv.read(&mut chunk[..want])).await;
                let n = match read {
                    Ok(read) => {
                        buffer = Some(chunk);
                        read?
                    }
                    Err(_) => {
                        buffer = Some(chunk);
                        if until < idle {
                            return Ok(Fetched::Paused);
                        }
                        bail!("no bytes for {:?}", self.config.idle);
                    }
                };
                if n == 0 {
                    bail!("stream ended with {remaining} bytes missing");
                }
                // The write owns the file, the bytes and a clone of `keep`
                // until it ends, even if this transfer is cancelled.
                let (handle, chunk) = (file.take().expect("file"), buffer.take().expect("buffer"));
                let hook = self.config.before_write.clone();
                let (handle, chunk, written) = blocking(keep, move || {
                    if let Some(hook) = &hook.0 {
                        hook();
                    }
                    let mut handle = handle;
                    let written = std::io::Write::write_all(&mut handle, &chunk[..n]);
                    (handle, chunk, written)
                })
                .await?;
                file = Some(handle);
                buffer = Some(chunk);
                written?;
                remaining -= n as u64;
                budget.bytes = budget.bytes.saturating_sub(n as u64);
            }
            Ok(Fetched::Complete)
        }
        .await;
        if let Some(handle) = file.take() {
            blocking(keep, move || handle.sync_all()).await??;
        }
        match result {
            // A turn that ends before any byte arrives is a stall, so the
            // pass moves on instead of waiting on this item again.
            Ok(Fetched::Paused) if remaining == length => bail!("no bytes before the turn ended"),
            other => other,
        }
    }

    /// Remove this transfer's own partial, coordinated with pruning.
    fn discard(&self, partial: &Path) {
        let _held = self.claims.hold();
        std::fs::remove_file(partial).ok();
    }

    /// Verify, then publish with the origin's proof only if the versions on
    /// disk are still `expected`. Publishing stages the copy as the item's
    /// candidate. The finalizer owns `keep` until its writes end, so a
    /// cancelled transfer cannot release the promise or the lease meanwhile.
    async fn activate(
        &self,
        entry: &Entry,
        partial: &Path,
        proof: &Proof,
        expected: Current,
        keep: Keep,
    ) -> Result<Activation> {
        let store = self.store.clone();
        let claims = self.claims.clone();
        let entry = entry.clone();
        let proof = proof.clone();
        let partial = partial.to_path_buf();
        let before_publish = self.config.before_publish.clone();
        tokio::task::spawn_blocking(move || -> Result<Activation> {
            let _keep = keep;
            if let Err(rejection) = store.verify(&entry, &partial)? {
                return Ok(Activation::Rejected(rejection));
            }
            if Current::read(&store, &entry.id) != expected {
                tracing::info!(item = %entry.id, "a newer version arrived during the copy");
                return Ok(Activation::Superseded);
            }
            if let Some(hook) = &before_publish.0 {
                hook();
            }
            // Publication moves the partial away; a size decision must not
            // count it meanwhile.
            let _held = claims.hold();
            store.publish(&entry, &partial, &proof)?;
            Ok(Activation::Published)
        })
        .await?
    }
}

/// The item lease (with its claim on the partial) and the space promised for this
/// attempt. Each blocking operation holds a clone until it ends.
#[derive(Clone)]
struct Keep {
    _lease: Arc<Lease>,
    _room: Arc<Promise>,
}

/// Run `work` on a blocking thread that holds `keep` until it returns.
async fn blocking<T: Send + 'static>(
    keep: &Keep,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    let keep = keep.clone();
    Ok(tokio::task::spawn_blocking(move || {
        let _keep = keep;
        work()
    })
    .await?)
}
