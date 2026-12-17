//! Local administration uses the running node, never a second owner of its files.
use anyhow::{bail, ensure, Context, Result};
use reader_node::{Node, Waiting};
use serde::{Deserialize, Serialize};
use std::{fmt::Write, os::unix::fs::PermissionsExt, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};

#[derive(Debug, clap::Subcommand, Serialize, Deserialize)]
pub enum Command {
    /// Show this node's public identity and name.
    Show,
    /// Show group members and current reachability.
    Members,
    /// Show waiting nodes and the codes to compare on both devices.
    Waiting,
    /// Admit the waiting node with this exact six-digit code.
    Admit { code: String },
    /// Refuse the waiting node with this exact six-digit code.
    Refuse { code: String },
    /// Remove a current member by public identity.
    Remove { id: String },
    /// Persist a new name for this server.
    Rename { name: String },
    /// Ask the group at this web address (for example http://hub:4288) to
    /// admit this server. Run again to resume after a restart or expiry.
    Join {
        url: String,
        /// Join even though this server already holds reading places.
        #[arg(long)]
        merge_progress: bool,
    },
    /// List item IDs that another library holds as a different file, and
    /// members whose library is not verified yet. Their progress is held.
    Conflicts,
}

impl Command {
    pub async fn run(&self, cache: &Path) -> Result<()> {
        let mut stream = UnixStream::connect(cache.join("node/control.sock"))
            .await
            .context("connect to running comics server")?;
        stream.write_all(&serde_json::to_vec(self)?).await?;
        stream.shutdown().await?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await?;
        let result: Result<String, String> = serde_json::from_slice(&response)?;
        print!("{}", result.map_err(anyhow::Error::msg)?);
        Ok(())
    }

    async fn execute(self, node: &Node, cache: &Path) -> Result<String> {
        let mut output = String::new();
        match self {
            Self::Show => writeln!(output, "{}\t{}", node.id(), node.identity().await.name)?,
            Self::Members => {
                for member in node.members().await {
                    let status = if node.id() == member.id {
                        "self"
                    } else if node.reachable(member.id).await {
                        "reachable"
                    } else {
                        "offline"
                    };
                    writeln!(output, "{}\t{}\t{}", member.id, status, member.name)?;
                }
            }
            Self::Waiting => {
                for waiting in node.waiting().await {
                    writeln!(
                        output,
                        "{}\t{}\t{}",
                        waiting.code, waiting.member.id, waiting.member.name
                    )?;
                }
            }
            Self::Admit { ref code } | Self::Refuse { ref code } => {
                let waiting = lookup(node, code).await?;
                if matches!(self, Self::Admit { .. }) {
                    node.admit(&waiting).await?;
                    writeln!(output, "admitted {}", waiting.member.id)?;
                } else {
                    refuse(node, &waiting).await?;
                    writeln!(output, "refused {}", waiting.member.id)?;
                }
            }
            Self::Remove { id } => {
                let member = id.parse()?;
                if let Some(w) = node
                    .waiting()
                    .await
                    .into_iter()
                    .find(|w| w.member.id == member)
                {
                    bail!("device is waiting; use refuse {}", w.code);
                }
                node.remove(member).await?;
                writeln!(output, "removed {id}")?;
            }
            Self::Rename { name } => {
                node.rename(&name).await?;
                writeln!(output, "renamed {name}")?;
            }
            Self::Join {
                url,
                merge_progress,
            } => output = super::join::join(node, &url, merge_progress).await?,
            Self::Conflicts => {
                output = crate::identity::registry::report(cache, node.id(), &node.members().await)?
            }
        }
        Ok(output)
    }
}

async fn lookup(node: &Node, code: &str) -> Result<Waiting> {
    let mut matches = node.waiting().await.into_iter().filter(|w| w.code == code);
    let Some(waiting) = matches.next() else {
        bail!("no waiting device has that code")
    };
    ensure!(
        matches.next().is_none(),
        "multiple waiting nodes share that code"
    );
    Ok(waiting)
}

async fn refuse(node: &Node, waiting: &Waiting) -> Result<()> {
    match node.refuse(waiting).await {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
            bail!("waiting list changed; check waiting before trying again")
        }
        result => Ok(result?),
    }
}

async fn handle(mut socket: UnixStream, node: Arc<Node>, cache: &Path) -> Result<()> {
    let mut bytes = Vec::new();
    (&mut socket).take(4097).read_to_end(&mut bytes).await?;
    ensure!(bytes.len() <= 4096, "oversized control message");
    let command: Command = serde_json::from_slice(&bytes)?;
    let reply = command
        .execute(&node, cache)
        .await
        .map_err(|e| e.to_string());
    socket.write_all(&serde_json::to_vec(&reply)?).await?;
    Ok(())
}

/// Call only while holding the cache's InstanceLock. A crashed process can
/// leave its socket behind; the private parent directory gates all access.
pub fn listen(cache: &Path, node: Arc<Node>) -> Result<tokio::task::JoinHandle<()>> {
    let dir = cache.join("node");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let path = dir.join("control.sock");
    if path.try_exists()? {
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let cache = cache.to_path_buf();
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((socket, _)) => {
                    let node = node.clone();
                    let cache = cache.clone();
                    tokio::spawn(async move {
                        if let Ok(Err(error)) =
                            timeout(Duration::from_secs(15), handle(socket, node, &cache)).await
                        {
                            tracing::warn!(%error,"control request failed");
                        }
                    });
                }
                Err(error) => {
                    tracing::warn!(%error,"control socket unavailable");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_node::InMemoryNetwork;

    #[tokio::test]
    async fn admission_between_lookup_and_refusal_preserves_member() {
        timeout(Duration::from_secs(8), async {
            let root = tempfile::tempdir().unwrap();
            let net = InMemoryNetwork::new(Default::default());
            let host = Node::open(root.path().join("host"), "Host", Some(net.clone()))
                .await
                .unwrap();
            let phone = Node::open(root.path().join("phone"), "Phone", Some(net))
                .await
                .unwrap();
            host.introduce(phone.identity().await).await.unwrap();
            let code = phone.ask(host.id()).await.unwrap();
            let shown = lookup(&host, &code).await.unwrap();
            host.admit(&shown).await.unwrap();
            let admitted = host.records().await;
            let result = refuse(&host, &shown).await;
            assert!(host.members().await.iter().any(|m| m.id == phone.id()));
            assert_eq!(host.records().await, admitted);
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("waiting list changed"));
        })
        .await
        .unwrap();
    }
}
