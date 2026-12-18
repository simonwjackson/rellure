//! Adding a file: one library is asked at a time, known libraries first,
//! so the same file is never stored twice by two of them.
use super::*;
use comics_rpc::upload::{UploadOutcome, UploadRequest, UploadSkip, MAX_UPLOAD};

impl Device {
    pub(super) async fn add(&self, path: &Path) -> Result<Added> {
        let size = tokio::fs::metadata(path)
            .await
            .map_err(unavailable)?
            .len();
        if size > MAX_UPLOAD {
            return Ok(Added::Skipped(Skip::TooLarge));
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or(Failure::Unavailable)?;
        let request = UploadRequest { name, size };
        for id in self.add_targets().await {
            match wire::upload(&self.node, id, path, &request).await {
                Ok(outcome) => return Ok(outcome.into()),
                Err(error) => tracing::debug!(%error, %id, "a member did not take an upload"),
            }
        }
        Err(Failure::Unreachable {
            server: self.server.clone(),
        })
    }

    /// Reachable libraries this device has read a catalog from, then any
    /// other reachable member (a reader drops the stream unanswered).
    async fn add_targets(&self) -> Vec<NodeId> {
        let reachable = self.peers().await;
        let own = self.node.id();
        let mut targets: Vec<NodeId> = self
            .libraries()
            .into_iter()
            .filter(|id| reachable.contains(id))
            .collect();
        for id in reachable {
            if id != own && !targets.contains(&id) {
                targets.push(id);
            }
        }
        targets
    }
}

impl From<UploadOutcome> for Added {
    fn from(outcome: UploadOutcome) -> Self {
        match outcome {
            UploadOutcome::Added { name } => Added::Kept { name },
            UploadOutcome::Skipped { reason } => Added::Skipped(match reason {
                UploadSkip::Unsupported => Skip::Unsupported,
                UploadSkip::Duplicate => Skip::Duplicate,
                UploadSkip::Drm => Skip::Drm,
                UploadSkip::Damaged => Skip::Damaged,
                UploadSkip::TooLarge => Skip::TooLarge,
                UploadSkip::NoSpace => Skip::NoSpace,
                UploadSkip::Failed => Skip::Failed,
            }),
        }
    }
}
