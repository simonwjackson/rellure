use super::*;
use reader_node::{JoinState as Phase, NodeId};
use std::io::ErrorKind;

const RETRY: Duration = Duration::from_secs(5);

impl Device {
    pub(super) async fn introduce(self: Rc<Self>) {
        if self.joined().await.is_ok() || self.node.join_state().await == Phase::Refused {
            return;
        }
        let host = match self.node.asking().await {
            Some(host) => host,
            None => match self.invitation(None).await {
                Some(host) => host,
                None => return,
            },
        };
        let mut events = self.node.events();
        let mut reported = false;
        loop {
            match self.node.join_state().await {
                Phase::Refused | Phase::Joined => return,
                Phase::Waiting => {
                    if !reported {
                        if let Some(code) = self.node.join_code().await {
                            tracing::info!(code, "waiting for reader group admission");
                            reported = true;
                        }
                    }
                    // Deadlines pass without a GroupChanged notification.
                    let _ = tokio::time::timeout(Duration::from_secs(1), events.recv()).await;
                }
                Phase::Standalone | Phase::Asking | Phase::Expired => {
                    // ask resumes a live exchange and checks for offline approval
                    // before replacing an expired proof.
                    reported = false;
                    match self.node.ask(host).await {
                        Ok(_) => (),
                        Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                        Err(e) if e.kind() == ErrorKind::NotFound => {
                            tokio::time::sleep(RETRY).await;
                            if self.invitation(Some(host)).await.is_none() {
                                return;
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                            self.joining.replace(JoinState::Refused);
                            return;
                        }
                        Err(e) => {
                            tracing::warn!(%e,"could not start reader pairing");
                            tokio::time::sleep(RETRY).await;
                        }
                    }
                }
            }
        }
    }

    // HTTP may renew an invitation. It cannot replace the pinned host.
    async fn invitation(&self, pinned: Option<NodeId>) -> Option<NodeId> {
        if self.server.is_empty() {
            return None;
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .ok()?;
        while !matches!(self.node.join_state().await, Phase::Joined | Phase::Refused) {
            self.joining.replace(JoinState::Asking);
            let identity = self.node.identity().await;
            let request = RpcRequest::NodeJoin(NodeJoinRequest {
                id: identity.id.to_string(),
                name: identity.name,
            });
            if let Ok(reply) = client
                .post(format!("{}/rpc", self.server))
                .json(&request)
                .send()
                .await
            {
                if reply.status() == reqwest::StatusCode::FORBIDDEN {
                    self.joining.replace(JoinState::Refused);
                    return None;
                }
                if let Ok(RpcResponse::NodeJoin(NodeJoinOutcome::Pending(host))) =
                    reply.json::<RpcResponse>().await
                {
                    if let Ok(id) = host.id.parse() {
                        if pinned.is_some_and(|expected| expected != id) {
                            tracing::error!(%id,?pinned,"refusing reader pairing: introduction host identity changed");
                            self.joining.replace(JoinState::Refused);
                            return None;
                        }
                        return Some(id);
                    }
                }
            }
            if pinned.is_none() {
                self.joining.replace(JoinState::NotAsked);
            }
            tokio::time::sleep(RETRY).await;
        }
        None
    }
}
