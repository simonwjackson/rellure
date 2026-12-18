//! One request and response per authenticated stream. Lengths and status are
//! unsigned big-endian. RPC uses u32-length JSON in each direction. Content
//! takes a u32-length UTF-8 path (including optional query) and returns the
//! HTTP status (u16), byte count (u64), then the bytes. Early EOF is failure.
//! Content paths under `mirror::PREFIX` go to the mirror origin, not HTTP.
pub mod control;
pub mod gate;
mod join;
use crate::{
    api::{content_router, AppState},
    ingest::space::Reserve,
    mirror::{self, fetch, origin::Origin},
    upload::Uploads,
};
use anyhow::{ensure, Result};
use axum::{body::Body, http::Request, Router};
use gate::{ContentVerdict, Gate};
use reader_node::{Channel, Incoming, Node, Stream};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
    time::timeout,
};
use tokio_stream::StreamExt;
use tower::ServiceExt;

/// Serve members and replicate their libraries (D24).
pub async fn serve(node: Arc<Node>, state: Arc<AppState>) -> Result<()> {
    serve_with(node, state, Some(fetch::Config::default())).await
}

/// `None` answers mirror requests but runs no passes; tests drive them
/// with `fetch::Mirror` themselves. A config with `copy: false` runs
/// identity checks only. Dropping this future stops the passes.
pub async fn serve_with(
    node: Arc<Node>,
    state: Arc<AppState>,
    mirror: Option<fetch::Config>,
) -> Result<()> {
    let content = content_router(state.clone());
    let origin = Arc::new(Origin::new(node.clone(), state.clone()));
    // A JoinSet aborts its task on drop, so the copier ends with serve.
    let _copier = mirror.map(|config| {
        let copier = Arc::new(fetch::Mirror::new(node.clone(), state.clone(), config));
        let mut task = JoinSet::new();
        task.spawn(copier.run());
        task
    });
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            Some(result) = jobs.join_next() => if let Err(error) = result {tracing::warn!(%error,"node request task failed");},
            incoming = node.accept(), if jobs.len()<64 => {
                let incoming = incoming?;
                let state = state.clone();
                let content = content.clone();
                let origin = origin.clone();
                let node = node.clone();
                jobs.spawn(async move {
                    if let Err(error)=exchange(incoming,state,content,origin,node).await {
                        tracing::debug!(%error,"node request failed");
                    }
                });
            }
        }
    }
}

async fn request(stream: &mut Stream) -> Result<Vec<u8>> {
    let len = stream.recv.read_u32().await? as usize;
    ensure!(len <= 256 * 1024, "oversized node request");
    let mut bytes = vec![0; len];
    stream.recv.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn exchange(
    Incoming {
        mut stream,
        channel,
        peer,
    }: Incoming,
    state: Arc<AppState>,
    content: Router,
    origin: Arc<Origin>,
    node: Arc<Node>,
) -> Result<()> {
    if channel == Channel::Records {
        return Ok(());
    }
    let bytes = timeout(Duration::from_secs(30), request(&mut stream)).await??;
    match channel {
        Channel::Rpc => {
            gate::classified(&state, peer).await;
            let members = member_ids(&node).await;
            let response = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                let request = serde_json::from_slice(&bytes)?;
                Ok(serde_json::to_vec(
                    &Gate::new(&state, &members).rpc(request),
                )?)
            })
            .await??;
            stream.send.write_u32(response.len().try_into()?).await?;
            stream.send.write_all(&response).await?;
        }
        Channel::Content => {
            let path = std::str::from_utf8(&bytes)?;
            if path.trim_start_matches('/').starts_with(mirror::PREFIX) {
                origin.respond(&mut stream, path).await?
            } else {
                gate::classified(&state, peer).await;
                let members = member_ids(&node).await;
                let asked = path.to_owned();
                let verdict = tokio::task::spawn_blocking(move || {
                    Gate::new(&state, &members).content(&asked)
                })
                .await?;
                match verdict {
                    ContentVerdict::Allow => send_content(&mut stream, content, path).await?,
                    ContentVerdict::Deny(status) => {
                        stream.send.write_u16(status).await?;
                        stream.send.write_u64(0).await?;
                    }
                }
            }
        }
        Channel::Upload => upload(&mut stream, &bytes, &state).await?,
        Channel::Records => unreachable!(),
    }
    stream.send.shutdown().await?;
    Ok(())
}

/// A member adds one file. Only a library that takes changes keeps it.
async fn upload(stream: &mut Stream, header: &[u8], state: &AppState) -> Result<()> {
    use comics_rpc::upload::{UploadOutcome, UploadRequest, UploadSkip, MAX_UPLOAD_HEADER};
    ensure!(
        header.len() <= MAX_UPLOAD_HEADER as usize,
        "oversized upload header"
    );
    let request: UploadRequest = serde_json::from_slice(header)?;
    let outcome = match state.mutations_enabled {
        true => {
            let uploads = Uploads::new(&state.library_locations, Reserve::default());
            uploads.receive(&request, &mut stream.recv).await?
        }
        false => UploadOutcome::Skipped {
            reason: UploadSkip::Failed,
        },
    };
    if matches!(outcome, UploadOutcome::Added { .. }) {
        let _ = state.rescan_tx.try_send(());
    }
    let reply = serde_json::to_vec(&outcome)?;
    stream.send.write_u32(reply.len().try_into()?).await?;
    stream.send.write_all(&reply).await?;
    Ok(())
}

async fn member_ids(node: &Node) -> Vec<reader_node::NodeId> {
    node.members().await.into_iter().map(|m| m.id).collect()
}

async fn send_content(stream: &mut Stream, router: Router, path: &str) -> Result<()> {
    // No web fallback, local control socket, or arbitrary URL fetch.
    let request = Request::get(format!("/{}", path.trim_start_matches('/'))).body(Body::empty())?;
    let response = router.oneshot(request).await?;
    let status = response.status().as_u16();
    let length = response
        .headers()
        .get("content-length")
        .and_then(|h| h.to_str().ok()?.parse::<u64>().ok());
    let mut body = response.into_body().into_data_stream();
    stream.send.write_u16(status).await?;
    if let Some(len) = length {
        stream.send.write_u64(len).await?;
        while let Some(chunk) = body.next().await {
            stream.send.write_all(&chunk?).await?;
        }
    } else {
        // Generated narration has no Content-Length. Spool privately so even a
        // connection cut during playback cannot be mistaken for a complete file.
        let mut file =
            tokio::fs::File::from_std(tokio::task::spawn_blocking(tempfile::tempfile).await??);
        let mut len = 0;
        while let Some(chunk) = body.next().await {
            let bytes = chunk?;
            file.write_all(&bytes).await?;
            len += bytes.len() as u64;
        }
        tokio::io::AsyncSeekExt::rewind(&mut file).await?;
        stream.send.write_u64(len).await?;
        tokio::io::copy(&mut file, &mut stream.send).await?;
    }
    Ok(())
}
