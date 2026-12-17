//! A headless server joins an existing group the way a reader does: it
//! introduces itself over the host's HTTP RPC, then pairs over the node
//! network, and a member admits it with the shown code. Re-run to resume.
use crate::rpc::contract::{NodeJoinOutcome, NodeJoinRequest, RpcRequest, RpcResponse};
use anyhow::{bail, Context, Result};
use reader_node::{JoinState, Key, Node, NodeId};
use std::{io::ErrorKind, time::Duration};
use tokio::time::timeout;

/// Stays below the control socket's 15 s request limit.
const BUDGET: Duration = Duration::from_secs(12);

pub async fn join(node: &Node, url: &str, merge_progress: bool) -> Result<String> {
    let state = node.join_state().await;
    if state == JoinState::Joined {
        bail!(
            "this server already belongs to a group of {} nodes; it does not join another",
            node.members().await.len()
        );
    }
    let pinned = node.asking().await;
    if pinned.is_none() && !merge_progress {
        let places = node.records().await;
        let places = places
            .iter()
            .filter(|r| matches!(r.key, Key::Progress(_)))
            .count();
        if places > 0 {
            bail!("this server holds {places} reading places; joining merges them into the group. Run join again with --merge-progress to merge them");
        }
    }
    let note = match state {
        JoinState::Refused => "the previous request was refused; asking again\n",
        JoinState::Expired => "the previous request expired; asking again\n",
        _ => "",
    };
    if let Ok(reply) = timeout(BUDGET, ask(node, url, pinned)).await {
        return Ok(format!("{note}{}", reply?));
    }
    if node.asking().await.is_none() {
        bail!("the host at {url} did not answer");
    }
    // The durable attempt continues in the background, also after a restart.
    Ok(format!("{note}asking\nthe host has not answered over the node network yet; run join again to see the code\n"))
}

async fn ask(node: &Node, url: &str, pinned: Option<NodeId>) -> Result<String> {
    let host = introduce(node, url, pinned).await?;
    let mut renewed = false;
    loop {
        match node.ask(host).await {
            Ok(code) => {
                let next = format!("compare this code, then run on the host: admit {code}");
                return Ok(format!("waiting\t{code}\t{host}\n{next}\n"));
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                return Ok(format!("joined\t{host}\n"))
            }
            // The host's invitation lapsed before pairing finished; renew it once.
            Err(e) if e.kind() == ErrorKind::NotFound && !renewed => {
                renewed = true;
                introduce(node, url, Some(host)).await?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                bail!("the host has no open invitation for this server; run join again")
            }
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                bail!("the host refused this server; run join again to ask anew")
            }
            Err(e) if e.kind() == ErrorKind::InvalidInput => {
                bail!("this server cannot ask {host}: it is already pinned to another host or holds a group")
            }
            Err(e) => return Err(e).context("could not ask the host"),
        }
    }
}

/// Carries only this node's public identity. The host's id must match the
/// pinned host: a changed key or a different server is never trusted.
async fn introduce(node: &Node, url: &str, pinned: Option<NodeId>) -> Result<NodeId> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("invalid host URL {url}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("host URL must use http or https");
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()?;
    let identity = node.identity().await;
    let request = RpcRequest::NodeJoin(NodeJoinRequest {
        id: identity.id.to_string(),
        name: identity.name,
    });
    let reply = client
        .post(format!("{}/rpc", url.trim_end_matches('/')))
        .json(&request)
        .send()
        .await
        .with_context(|| format!("cannot reach the host at {url}"))?
        .error_for_status()
        .with_context(|| format!("the host at {url} rejected the introduction"))?;
    let host: NodeId = match reply.json::<RpcResponse>().await? {
        RpcResponse::NodeJoin(NodeJoinOutcome::Pending(host)) => host.id.parse()?,
        RpcResponse::NodeJoin(NodeJoinOutcome::Unavailable) => bail!(
            "the host at {url} cannot take this server now: it may be joining a group itself, or this server is already a member"
        ),
        _ => bail!("the host at {url} gave an unexpected reply"),
    };
    if let Some(pinned) = pinned.filter(|&p| p != host) {
        bail!("host identity changed: this server is pinned to {pinned}, but {url} answers as {host}; refusing to join");
    }
    Ok(host)
}
