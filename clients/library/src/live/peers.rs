use super::records::Entry;
use super::*;
use reader_node::{Event, JoinState as NodeJoin};

// The UI must confirm one request, not a public key that may ask again.
fn request_id(w: &reader_node::Waiting) -> Result<String> {
    let bytes = serde_json::to_vec(w).map_err(unavailable)?;
    Ok(format!("request:{}", blake3::hash(&bytes)))
}
impl Device {
    pub(super) async fn joined(&self) -> Result<()> {
        // Removing the last other member leaves a one-node group, not a
        // fresh install. Its membership tombstone still identifies that group.
        match self.node.join_state().await {
            NodeJoin::Joined => Ok(()),
            NodeJoin::Standalone
                if self.node.records().await.iter().any(|r| {
                    matches!(r.key,reader_node::Key::Membership(id) if id!=self.node.id())
                        && r.value.is_empty()
                }) =>
            {
                Ok(())
            }
            _ => Err(Failure::NotJoined),
        }
    }
    pub(super) async fn devices(&self) -> Result<Devices> {
        let own = self.node.identity().await;
        let join = match self.node.join_state().await {
            NodeJoin::Refused => JoinState::Refused,
            NodeJoin::Joined => JoinState::Joined,
            NodeJoin::Asking | NodeJoin::Expired
                if *self.joining.borrow() == JoinState::Refused =>
            {
                JoinState::Refused
            }
            NodeJoin::Asking | NodeJoin::Expired => JoinState::Asking,
            NodeJoin::Waiting => match self.node.join_code().await {
                Some(code) => JoinState::Waiting { code },
                None => JoinState::Asking,
            },
            NodeJoin::Standalone if self.joined().await.is_ok() => JoinState::Joined,
            NodeJoin::Standalone => self.joining.borrow().clone(),
        };
        let mut members = Vec::new();
        let mut waiting = Vec::new();
        if join == JoinState::Joined {
            for m in self.node.members().await {
                let id = m.id.to_string();
                let is_self = m.id == own.id;
                let reachable = is_self || self.node.reachable(m.id).await;
                members.push(Member {
                    last_seen: self.records.borrow().last_seen.get(&id).copied(),
                    id,
                    name: m.name,
                    is_self,
                    reachable,
                });
            }
            waiting = self
                .node
                .waiting()
                .await
                .into_iter()
                .map(|w| {
                    Ok(Waiting {
                        id: request_id(&w)?,
                        name: w.member.name,
                        code: w.code,
                    })
                })
                .collect::<Result<_>>()?;
        }
        Ok(Devices {
            name: own.name,
            join,
            members,
            waiting,
        })
    }
    pub(super) async fn change_member(&self, id: &str, admit: bool) -> Result<Devices> {
        self.joined().await?;
        if id.starts_with("request:") {
            let shown = self
                .node
                .waiting()
                .await
                .into_iter()
                .find(|w| request_id(w).as_deref() == Ok(id))
                .ok_or(Failure::NotFound)?;
            if admit {
                self.node.admit(&shown).await
            } else {
                self.node.refuse(&shown).await
            }
        } else if admit {
            return Err(Failure::NotFound);
        } else {
            let id = id.parse().map_err(|_| Failure::NotFound)?;
            self.node.remove(id).await
        }
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidInput {
                Failure::NotFound
            } else {
                Failure::Unavailable
            }
        })?;
        self.devices().await
    }
    pub(super) async fn apply_name(&self, name: &str) -> Result<()> {
        if self.node.identity().await.name != name {
            self.node.rename(name).await.map_err(unavailable)?;
        }
        Ok(())
    }
    pub(super) async fn observe(&self, mut pending_name: Option<String>) {
        let mut events = self.node.events();
        // Markers merged between open and this subscription.
        self.adopt_markers().await;
        loop {
            // Admission installs the authenticated name. Correct it only after
            // that snapshot is committed, including admission before subscribe.
            if pending_name.is_some() && self.node.join_state().await == NodeJoin::Joined {
                if let Some(name) = pending_name.take() {
                    if let Err(error) = self.apply_name(&name).await {
                        tracing::error!(?error, "could not rename admitted reader");
                    }
                }
            }
            match events.recv().await {
                Ok(Event::RecordChanged(reader_node::Key::Progress(id))) => {
                    if self.adopt_marker(&id).await {
                        continue;
                    }
                    let _ = self.update(|r| {
                        r.recent.retain(|k| *k != id);
                        r.recent.insert(0, id);
                        Ok(())
                    });
                }
                Ok(Event::Reachable(id) | Event::Unreachable(id)) => {
                    let _ = self.update(|r| {
                        r.last_seen.insert(
                            id.to_string(),
                            time::OffsetDateTime::now_utc().unix_timestamp() as u64,
                        );
                        Ok(())
                    });
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                // Membership decides which evidence verifies.
                Ok(Event::GroupChanged)
                | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    self.adopt_markers().await
                }
                _ => {}
            }
        }
    }
    pub(super) async fn content_place(&self, id: &str) -> Result<ContentPlace> {
        self.check(id).await?;
        let entry = self.records.borrow().entry(id)?.clone();
        let req = match &entry {
            Entry::Comic(_) => RpcRequest::BookOpen(BookIdRequest { book_id: id.into() }),
            Entry::Book(b) => RpcRequest::PublicationOpen(PublicationOpenRequest {
                book_id: id.into(),
                generation: b.generation.clone(),
            }),
        };
        let mut known = self
            .records
            .borrow()
            .offers
            .get(id)
            .cloned()
            .unwrap_or_default();
        let fits = |r: &RpcResponse| holders::same_version(&entry, r);
        for (peer, holds) in self.probe(&req, &fits).await {
            let Some(holds) = holds else { continue };
            let key = peer.to_string();
            known.retain(|v| v != &key);
            if holds {
                known.push(key);
            }
        }
        self.update(|r| {
            r.offers.insert(id.into(), known.clone());
            Ok(())
        })?;
        let mut holders = self.devices().await?.members;
        holders.retain(|m| !m.is_self && known.contains(&m.id));
        holders.sort_by_key(|m| !m.reachable);
        Ok(ContentPlace {
            on_device: self.kept(&entry),
            holders,
        })
    }
}
