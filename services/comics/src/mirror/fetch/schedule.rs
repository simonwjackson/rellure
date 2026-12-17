//! Member turns. Each reachable member has at most one pass; its turns run
//! in round-robin order, at most `peers_at_once` at a time. A pass that
//! fails while its member stays reachable, for example the first request
//! right after a member joins, is tried again after `retry`, doubling up
//! to `interval` while it keeps failing.
use super::{Mirror, Pass, Summary};
use anyhow::Result;
use reader_node::{Event, NodeId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::{Id, JoinSet};

/// Passes waiting for a turn, and the members that have a pass.
#[derive(Default)]
struct Queue {
    waiting: VecDeque<Pass>,
    /// Members with a pass, waiting or running.
    active: HashSet<NodeId>,
    /// Members asked for again while their pass was going. One new pass
    /// follows when it ends, however many requests came; the running pass
    /// keeps its place, so frequent requests cannot hold back its tail.
    again: HashSet<NodeId>,
    /// Passes in a row that failed, per member; cleared by a finished pass.
    failures: HashMap<NodeId, u32>,
}

impl Queue {
    fn want(&mut self, peer: NodeId) {
        if self.active.insert(peer) {
            self.waiting.push_back(Pass::new(peer));
        } else {
            self.again.insert(peer);
        }
    }

    /// The turn on `pass` ended. The member goes to the back of the line
    /// while its pass has work, then once more for a requested follow-up.
    /// None for `pass` means it failed; the result is then how many passes
    /// in a row failed, for the retry delay.
    fn returned(&mut self, pass: Option<Pass>, peer: NodeId) -> Option<u32> {
        let failed = match pass {
            Some(pass) if !pass.finished() => {
                self.waiting.push_back(pass);
                return None;
            }
            Some(_) => {
                self.failures.remove(&peer);
                None
            }
            None => {
                let failures = self.failures.entry(peer).or_default();
                *failures = failures.saturating_add(1);
                Some(*failures)
            }
        };
        if self.again.remove(&peer) {
            self.waiting.push_back(Pass::new(peer));
            return None;
        }
        self.active.remove(&peer);
        failed
    }
}

/// `retry` doubled for each earlier failure in a row, at most `cap`.
fn backoff(retry: Duration, cap: Duration, failures: u32) -> Duration {
    retry
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(cap)
}

impl Mirror {
    pub async fn run(self: Arc<Self>) {
        let mut events = self.node.events();
        let mut timer = tokio::time::interval(self.config.interval);
        let mut queue = Queue::default();
        let mut turns = JoinSet::new();
        let mut running: HashMap<Id, NodeId> = HashMap::new();
        // One waiting retry per member at most.
        let mut retries = JoinSet::new();
        let mut retrying = HashSet::new();
        // A held title asks for an identity check at once.
        let mut wanted = match self.identity() {
            Some(identity) => identity.wanted(),
            None => tokio::sync::watch::channel(0).1,
        };
        loop {
            while turns.len() < self.config.peers_at_once.max(1) {
                let Some(pass) = queue.waiting.pop_front() else {
                    break;
                };
                let peer = pass.peer;
                let mirror = self.clone();
                let task = turns.spawn(async move { mirror.take_turn(pass).await });
                running.insert(task.id(), peer);
            }
            tokio::select! {
                Ok(()) = wanted.changed() => {
                    for peer in self.reachable().await {
                        queue.want(peer);
                    }
                }
                _ = timer.tick() => {
                    // Maintenance runs even when no member offers anything.
                    self.prune().await;
                    for peer in self.reachable().await {
                        queue.want(peer);
                    }
                }
                event = events.recv() => match event {
                    Ok(Event::Reachable(peer)) => queue.want(peer),
                    Err(RecvError::Lagged(_)) => {
                        for peer in self.reachable().await {
                            queue.want(peer);
                        }
                    }
                    Err(RecvError::Closed) => return,
                    Ok(_) => {}
                },
                Some(done) = turns.join_next_with_id() => {
                    let (id, pass) = match done {
                        Ok((id, pass)) => (id, pass),
                        Err(error) => {
                            tracing::warn!(%error, "mirror turn failed");
                            (error.id(), None)
                        }
                    };
                    if let Some(peer) = running.remove(&id) {
                        if let Some(failures) = queue.returned(pass, peer) {
                            if retrying.insert(peer) {
                                let delay = backoff(self.config.retry, self.config.interval, failures);
                                retries.spawn(async move {
                                    tokio::time::sleep(delay).await;
                                    peer
                                });
                            }
                        }
                    }
                }
                Some(Ok(peer)) = retries.join_next() => {
                    retrying.remove(&peer);
                    // An unreachable member comes back with its Reachable event.
                    if self.node.reachable(peer).await {
                        queue.want(peer);
                    }
                }
            }
        }
    }

    /// One turn. None when the pass ended with an error, such as an
    /// unreachable member or a bad index page.
    async fn take_turn(&self, mut pass: Pass) -> Option<Pass> {
        let peer = pass.peer;
        let mut summary = Summary::default();
        let result: Result<()> = self.turn(&mut pass, &mut summary).await;
        if !summary.copied.is_empty() {
            tracing::info!(%peer, copied = summary.copied.len(), "mirrored items");
        }
        match result {
            Ok(()) => Some(pass),
            Err(error) => {
                tracing::debug!(%peer, %error, "mirror pass stopped");
                None
            }
        }
    }

    async fn reachable(&self) -> Vec<NodeId> {
        let mut peers = Vec::new();
        for member in self.node.members().await {
            if member.id != self.node.id() && self.node.reachable(member.id).await {
                peers.push(member.id);
            }
        }
        peers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> NodeId {
        "5866666666666666666666666666666666666666666666666666666666666666"
            .parse()
            .unwrap()
    }

    #[test]
    fn a_request_during_a_pass_keeps_its_place_and_adds_one_follow_up() {
        let mut queue = Queue::default();
        queue.want(peer());
        let mut pass = queue.waiting.pop_front().unwrap();
        pass.cursor = super::super::Cursor::After("000000000000000a".into());
        queue.want(peer());
        queue.want(peer());
        assert!(queue.waiting.is_empty(), "one pass per member");

        queue.returned(Some(pass), peer());
        let mut pass = queue.waiting.pop_front().unwrap();
        assert_eq!(
            pass.cursor,
            super::super::Cursor::After("000000000000000a".into())
        );

        pass.cursor = super::super::Cursor::End;
        queue.returned(Some(pass), peer());
        let follow_up = queue.waiting.pop_front().unwrap();
        assert_eq!(follow_up.cursor, super::super::Cursor::Start);
        assert!(queue.waiting.is_empty());

        assert_eq!(
            queue.returned(None, peer()),
            Some(1),
            "the follow-up failed"
        );
        queue.want(peer());
        queue.waiting.clear();
        assert_eq!(queue.returned(None, peer()), Some(2));
        assert!(queue.waiting.is_empty() && queue.active.is_empty());
    }

    #[test]
    fn a_failing_member_is_tried_again_later_and_later() {
        let (retry, cap) = (Duration::from_secs(30), Duration::from_secs(600));
        assert_eq!(backoff(retry, cap, 1), retry);
        assert_eq!(backoff(retry, cap, 3), Duration::from_secs(120));
        assert_eq!(backoff(retry, cap, 40), cap);

        let mut queue = Queue::default();
        queue.want(peer());
        queue.waiting.clear();
        assert_eq!(queue.returned(None, peer()), Some(1));
        queue.want(peer());
        let mut pass = queue.waiting.pop_front().unwrap();
        pass.cursor = super::super::Cursor::End;
        assert_eq!(queue.returned(Some(pass), peer()), None);
        assert!(
            queue.failures.is_empty(),
            "a finished pass clears the count"
        );
    }
}
