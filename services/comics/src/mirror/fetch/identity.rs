//! Identity hooks in the mirror pass (see `crate::identity`).
//!
//! Each accepted index page feeds its valid entries to the pass's staging,
//! which keeps only entries that share an ID with a local title under
//! another origin. Only a pass that read every page without an error
//! commits; a failed or partial pass leaves the member as it was. A member
//! without an index is a reader only if it says so on the role path.
use super::super::proof::Proven;
use super::super::Entry;
use super::{Mirror, Pass};
use crate::identity::registry::Registry;
use anyhow::Result;
use reader_node::NodeId;
use std::sync::Arc;
use tokio::io::AsyncReadExt;

impl Mirror {
    pub(super) fn identity(&self) -> Option<Arc<Registry>> {
        self.state.positions.identity()
    }

    /// Feed the entries of the page just accepted.
    pub(super) async fn observe_page(&self, pass: &mut Pass) -> Result<()> {
        let Some(registry) = self.identity() else {
            return Ok(());
        };
        if pass.identity.is_none() {
            let peer = pass.peer;
            let staging = tokio::task::spawn_blocking(move || registry.stage(peer)).await??;
            pass.identity = Some(staging);
        }
        let valid: Vec<Entry> = pass
            .pending
            .iter()
            .filter(|e| e.validate(self.config.max_item_bytes).is_ok())
            .cloned()
            .collect();
        if let Some(staging) = pass.identity.as_mut() {
            staging.add(&valid);
        }
        Ok(())
    }

    /// One step of the identity check after the last page: one origin
    /// proof, then one local file hash, then the commit. Each step is one
    /// bounded exchange or one file, and the turn checks its budget after
    /// each, so a member with many proofs or a cold batch of local hashes
    /// yields to the next member's turn. Index digests are claims: an entry
    /// counts only with a digest from its origin.
    pub(super) async fn identity_step(&self, pass: &mut Pass) -> Result<()> {
        let Some(registry) = self.identity() else {
            pass.identity = None;
            return Ok(());
        };
        let Pass {
            peer,
            identity,
            proofs,
            hashes,
            ..
        } = pass;
        let Some(staging) = identity.as_mut() else {
            return Ok(());
        };
        let proofs = proofs.get_or_insert_with(|| staging.wants_digest().into());
        if let Some(entry) = proofs.pop_front() {
            if let Ok(Proven::Valid(proof)) = self.proof(*peer, &entry).await {
                staging.proved(&entry, proof);
            }
            return Ok(());
        }
        // Only proven overlaps are listed; each is queued once.
        let hashes = hashes.get_or_insert_with(|| {
            staging
                .needs_local_digest()
                .into_iter()
                .filter(|id| staging.attempted(id).is_none())
                .collect()
        });
        if let Some(id) = hashes.pop_front() {
            // The staging moves into the blocking task and back; nothing
            // is cloned. A failed hash is recorded as an attempt.
            let mut staging = identity.take().expect("checked above");
            let peer = *peer;
            let registry = registry.clone();
            let hook = self.config.before_hash.clone();
            let (staging, result) = tokio::task::spawn_blocking(move || {
                if let Some(hook) = &hook.0 {
                    hook();
                }
                let result = registry.hash_local(&mut staging, &id);
                (staging, result.map_err(|e| (id, e)))
            })
            .await?;
            *identity = Some(staging);
            if let Err((id, error)) = result {
                tracing::warn!(%peer, item = %id, %error, "could not hash a local title");
            }
            return Ok(());
        }
        pass.proofs = None;
        pass.hashes = None;
        let Some(staging) = pass.identity.take() else {
            return Ok(());
        };
        // Every listed title was attempted, so the commit hashes nothing.
        tokio::task::spawn_blocking(move || registry.commit(staging)).await??;
        Ok(())
    }

    /// Ask a member without an index what it is. Only the explicit reader
    /// marker classifies it; an older server's 404 leaves it unverified.
    pub(super) async fn probe_role(&self, peer: NodeId) {
        let Some(registry) = self.identity() else {
            return;
        };
        let marker = comics_rpc::READER_ROLE;
        let answer = async {
            let Some((mut stream, length)) =
                self.status(peer, comics_rpc::MIRROR_ROLE_PATH).await?.1
            else {
                return Ok(false);
            };
            if length != marker.len() as u64 {
                return Ok(false);
            }
            let mut bytes = vec![0; marker.len()];
            tokio::time::timeout(self.config.exchange, stream.recv.read_exact(&mut bytes))
                .await??;
            anyhow::Ok(bytes == marker)
        };
        if let Ok(true) = answer.await {
            if let Err(error) = registry.reader(peer) {
                tracing::warn!(%peer, %error, "could not record a reader member");
            }
        }
    }
}
