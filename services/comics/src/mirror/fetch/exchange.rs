//! Request exchanges with one member. Each one, from opening the stream to
//! the end of a small reply, ends at the exchange limit.
use super::super::proof::{self, Proven};
use super::super::{Entry, Index, MAX_INDEX_BYTES, PREFIX};
use super::Mirror;
use anyhow::{anyhow, bail, ensure, Result};
use reader_node::{Channel, NodeId, Stream};
use std::future::Future;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

impl Mirror {
    async fn bounded<T>(&self, what: &str, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::time::timeout(self.config.exchange, work)
            .await
            .map_err(|_| anyhow!("member did not finish {what} in time"))?
    }

    /// The status and, for 200, the stream and the body length. The body is
    /// left for the caller to read.
    pub(super) async fn status(
        &self,
        peer: NodeId,
        path: &str,
    ) -> Result<(u16, Option<(Stream, u64)>)> {
        self.bounded("a request", self.open(peer, path)).await
    }

    async fn open(&self, peer: NodeId, path: &str) -> Result<(u16, Option<(Stream, u64)>)> {
        let mut stream = self.node.stream(peer, Channel::Content).await?;
        stream.send.write_u32(path.len().try_into()?).await?;
        stream.send.write_all(path.as_bytes()).await?;
        stream.send.shutdown().await?;
        let status = stream.recv.read_u16().await?;
        let length = stream.recv.read_u64().await?;
        Ok((status, (status == 200).then_some((stream, length))))
    }

    /// One page of the member's index after `after`.
    pub(super) async fn index_page(&self, peer: NodeId, after: Option<&str>) -> Result<Index> {
        let mut query = Vec::new();
        if let Some(after) = after {
            query.push(format!("after={after}"));
        }
        if let Some(limit) = self.config.index_page {
            query.push(format!("limit={limit}"));
        }
        let mut path = format!("{PREFIX}index");
        if !query.is_empty() {
            path = format!("{path}?{}", query.join("&"));
        }
        self.bounded("an index page", async {
            let (status, reply) = self.open(peer, &path).await?;
            let (mut stream, length) = reply.ok_or_else(|| anyhow!("index status {status}"))?;
            ensure!(length <= MAX_INDEX_BYTES, "oversized mirror index page");
            let mut bytes = vec![0; length as usize];
            stream.recv.read_exact(&mut bytes).await?;
            Ok(serde_json::from_slice(&bytes)?)
        })
        .await
    }

    /// Ask `peer` (the origin or a relay) for the origin's proof of
    /// `entry` and check it. Works while the origin is offline. A claimed
    /// origin that is not a current member is refused before any request.
    /// Err only for transport failures and the exchange limit; anything the
    /// peer says is a [`Proven`] case. The digest in an index entry is never
    /// trusted on its own.
    pub async fn proof(&self, peer: NodeId, entry: &Entry) -> Result<Proven> {
        if !proof::is_member(&self.node.members().await, entry) {
            return Ok(Proven::Stranger);
        }
        let path = format!(
            "{PREFIX}digest/{}?generation={}",
            entry.id, entry.generation
        );
        self.bounded("a digest", async {
            let (mut stream, length) = match self.open(peer, &path).await? {
                (200, Some(reply)) => reply,
                (404 | 409, _) => return Ok(Proven::Missing),
                (status, _) => bail!("digest status {status}"),
            };
            if length > proof::MAX_PROOF_BYTES {
                return Ok(Proven::Invalid(proof::Invalid::Encoding));
            }
            let mut bytes = vec![0; length as usize];
            stream.recv.read_exact(&mut bytes).await?;
            Ok(proof::judge(entry, &bytes))
        })
        .await
    }
}
