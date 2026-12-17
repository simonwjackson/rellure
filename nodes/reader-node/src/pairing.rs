//! Only this bounded handshake runs before admission. Both commitments are
//! pinned durably before either reveal. A reconnect replays the exact same
//! exchange, never a fresh choice against a value that was already revealed.
use crate::{
    network::Link,
    records::Records,
    state::{denied, invalid, validate, Attempt, Response, Store},
    Event, Key, Member, NodeId, Waiting,
};
use sha2::{Digest, Sha256};
use std::io;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Bytes = [u8; 32];
fn digest(tag: &[u8], host: NodeId, requester: NodeId, parts: &[&[u8]]) -> Bytes {
    let mut hash = Sha256::new()
        .chain_update(b"reader-node/pair/2")
        .chain_update(tag)
        .chain_update(host.as_bytes())
        .chain_update(requester.as_bytes());
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}
fn proof(
    host: NodeId,
    member: Member,
    host_random: Bytes,
    request_random: Bytes,
    expires: u64,
) -> Waiting {
    let session = digest(
        b"attempt",
        host,
        member.id,
        &[&host_random, &request_random],
    );
    let hash = digest(b"display", host, member.id, &[&session]);
    let code = format!(
        "{:06}",
        u32::from_be_bytes(hash[..4].try_into().unwrap()) % 1_000_000
    );
    Waiting {
        member,
        code,
        session,
        expires,
    }
}
impl Store {
    async fn pin(
        &self,
        peer: NodeId,
        local: Bytes,
        remote: Bytes,
        hosting: bool,
    ) -> io::Result<()> {
        self.update(move |d| {
            let now = d.clock.now();
            let a = if hosting {
                d.invites.get_mut(&peer)
            } else {
                d.outgoing.as_mut()
            }
            .ok_or_else(denied)?;
            if !a.live(now) || a.nonce != local || a.pinned.is_some_and(|v| v != remote) {
                return Err(denied());
            }
            if a.pinned.is_some() {
                return Ok(((), None));
            }
            a.pinned = Some(remote);
            Ok(((), Some(Event::GroupChanged)))
        })
        .await
    }
    pub async fn host_pair(&self, peer: NodeId, link: &Link, lifetime: u64) -> io::Result<()> {
        let host = self.id;
        let mut s = link.stream(false).await?;
        let exchange = s.recv.read_u8().await?;
        // A committed admission is an access decision, not a display code.
        // Only an authenticated member may receive this bootstrap snapshot.
        let group = {
            let d = self.data.lock().await;
            d.group.contains_key(&peer).then(|| d.records.membership())
        };
        if let Some(group) = group {
            let bytes = serde_json::to_vec(&group)?;
            s.send.write_u32(bytes.len() as u32).await?;
            s.send.write_all(&bytes).await?;
            link.closed().await;
            return Ok(());
        }
        if exchange != 1 {
            return Err(denied());
        }
        s.send.write_u32(0).await?;
        let mut commitment = [0; 32];
        s.recv.read_exact(&mut commitment).await?;
        let remote_deadline = s.recv.read_u64().await?;
        if remote_deadline <= self.clock.now() {
            return Err(denied());
        }
        let a = self
            .update(move |d| {
                let now = d.clock.now();
                if let Some(a) = d.invites.get(&peer).filter(|a| a.live(now)) {
                    return Ok((a.clone(), None));
                }
                // The same authenticated peer may renew an expired unanswered
                // request. A closed request always needs another introduction.
                if !d.waiting.get(&peer).is_some_and(|w| w.expires <= now) {
                    return Err(denied());
                }
                let fresh = d.reserve_invite(peer, lifetime)?;
                Ok((fresh, Some(Event::GroupChanged)))
            })
            .await?;
        let expires = a.expires.min(remote_deadline);
        self.pin(peer, a.nonce, commitment, true).await?;
        s.send
            .write_all(&digest(b"host", host, peer, &[&a.nonce]))
            .await?;
        s.send.write_u64(expires).await?;
        let mut random = [0; 32];
        s.recv.read_exact(&mut random).await?;
        if digest(b"request", host, peer, &[&random]) != commitment {
            return Err(denied());
        }
        let n = s.recv.read_u16().await? as usize;
        if n > 256 {
            return Err(invalid());
        }
        let mut name = vec![0; n];
        s.recv.read_exact(&mut name).await?;
        let name = String::from_utf8(name).map_err(|_| invalid())?;
        validate(&name)?;
        s.send.write_all(&a.nonce).await?;
        let w = proof(host, Member { id: peer, name }, a.nonce, random, expires);
        let mut ack = [0; 32];
        s.recv.read_exact(&mut ack).await?;
        if ack != w.session {
            return Err(denied());
        }
        self.update(move |d| {
            let now = d.clock.now();
            let active = d.invites.remove(&peer).ok_or_else(denied)?;
            if expires <= now
                || !active.live(now)
                || active.nonce != a.nonce
                || d.group.contains_key(&peer)
                || d.asking.is_some()
            {
                return Err(denied());
            }
            d.records
                .write(host, Key::Request(peer), serde_json::to_vec(&w)?)?;
            Ok(((), Some(Event::GroupChanged)))
        })
        .await?;
        link.reject(Response::Waiting);
        Ok(())
    }
    pub async fn request_pair(&self, host: NodeId, link: &Link, lifetime: u64) -> io::Result<()> {
        let me = self.id;
        let mut s = link.stream(true).await?;
        let exchange = {
            let d = self.data.lock().await;
            d.renew
                || d.outgoing
                    .as_ref()
                    .is_some_and(|a| a.live(d.clock.now()) && d.response.is_none())
        };
        s.send.write_u8(exchange as u8).await?;
        let n = s.recv.read_u32().await?;
        if n > 4_194_304 {
            return Err(invalid());
        }
        if n > 0 {
            let mut buf = vec![0; n as usize];
            s.recv.read_exact(&mut buf).await?;
            let group: Records = serde_json::from_slice(&buf)?;
            return self
                .update(move |d| {
                    if d.asking != Some(host) || d.outgoing.is_none() {
                        return Err(denied());
                    }
                    d.records.replace_group(group)?;
                    d.project()?;
                    if !d.group.contains_key(&me) || !d.group.contains_key(&host) {
                        return Err(denied());
                    }
                    d.asking = None;
                    d.response = None;
                    d.joined_via = Some(host);
                    d.outgoing = None;
                    d.renew = false;
                    Ok(((), Some(Event::GroupChanged)))
                })
                .await;
        }
        if !exchange {
            return Err(denied());
        }
        let (a, name) = self
            .update(move |d| {
                if d.asking != Some(host) {
                    return Err(denied());
                }
                let renew = d.renew;
                if renew {
                    d.outgoing = Some(Attempt::fresh(lifetime, d.clock.now()));
                    d.response = None;
                    d.renew = false;
                }
                Ok((
                    (d.outgoing.clone().ok_or_else(denied)?, d.group[&me].clone()),
                    renew.then_some(Event::GroupChanged),
                ))
            })
            .await?;
        s.send
            .write_all(&digest(b"request", host, me, &[&a.nonce]))
            .await?;
        s.send.write_u64(a.expires).await?;
        let mut commitment = [0; 32];
        s.recv.read_exact(&mut commitment).await?;
        let expires = s.recv.read_u64().await?;
        if expires > a.expires || expires <= self.clock.now() {
            return Err(denied());
        }
        self.pin(host, a.nonce, commitment, false).await?;
        s.send.write_all(&a.nonce).await?;
        s.send.write_u16(name.len() as u16).await?;
        s.send.write_all(name.as_bytes()).await?;
        let mut random = [0; 32];
        s.recv.read_exact(&mut random).await?;
        if digest(b"host", host, me, &[&random]) != commitment {
            return Err(denied());
        }
        let w = proof(host, Member { id: me, name }, random, a.nonce, expires);
        let ack = w.session;
        self.update(move |d| {
            let now = d.clock.now();
            let current = d.outgoing.as_mut().ok_or_else(denied)?;
            if !current.live(now) || current.nonce != a.nonce {
                return Err(denied());
            }
            current.expires = expires;
            current.proof = Some(w);
            Ok(((), Some(Event::GroupChanged)))
        })
        .await?;
        s.send.write_all(&ack).await?;
        link.closed().await;
        Ok(())
    }
}
