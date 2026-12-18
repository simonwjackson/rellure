use crate::{
    network::{offline, Link, Network},
    records::{Key, Record},
    signing::{self, Purpose, SIGNATURE_BYTES},
    state::*,
    InMemoryNetwork, NodeId, Stream,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{broadcast, mpsc, Mutex},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Channel {
    Rpc = 1,
    Content = 2,
    Records = 3,
    /// A member adds a file to a library (`comics_rpc::upload`).
    Upload = 4,
}
/// A commit-time guard over a blocker key's heads and the current members.
type Blocks = Box<dyn Fn(&[Record], &[NodeId]) -> bool + Send>;
/// When a commit-time guard runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    /// Only while the blocker key has heads.
    WithHeads,
    /// On every commit, so it can also judge the current members.
    Always,
}
pub struct Incoming {
    pub peer: NodeId,
    pub channel: Channel,
    pub stream: Stream,
}
struct Hub {
    store: Store,
    /// Identity key for [`Node::sign`] only; never leaves this struct.
    key: iroh::SecretKey,
    lifetime: u64,
    online: Mutex<BTreeMap<NodeId, Arc<Link>>>,
    incoming: mpsc::Sender<Incoming>,
    stop: CancellationToken,
}
pub struct Node {
    _writer: Writer,
    hub: Arc<Hub>,
    incoming: Mutex<Queue>,
}
/// Streams from sessions, and the one an `accept` took and has not decided
/// on yet. It stays here when that `accept` is dropped, so the next one
/// decides on it instead of losing it.
struct Queue {
    streams: mpsc::Receiver<Incoming>,
    taken: Option<Incoming>,
}
impl Drop for Node {
    fn drop(&mut self) {
        self.hub.stop.cancel()
    }
}
impl Node {
    /// Make or load this node; name is only used on first run. None uses iroh N0.
    /// WouldBlock means another node is live. After drop, open waits on the
    /// blocking pool for any last disk commit before loading the state.
    pub async fn open(
        root: impl AsRef<Path>,
        name: &str,
        network: Option<InMemoryNetwork>,
    ) -> io::Result<Self> {
        let clock = network
            .as_ref()
            .map(|n| n.clock.clone())
            .unwrap_or_default();
        let (store, key, writer) =
            Store::load(root.as_ref().to_owned(), name.into(), clock).await?;
        let (tx, mut rx) = mpsc::channel(64);
        let stop = CancellationToken::new();
        let lifetime = network.as_ref().map_or(600, |n| n.lifetime);
        let net = Network::bind(key.clone(), network, tx, stop.clone()).await?;
        let (incoming, queue) = mpsc::channel(64);
        let hub = Arc::new(Hub {
            store,
            key,
            lifetime,
            online: Default::default(),
            incoming,
            stop: stop.clone(),
        });
        let h = hub.clone();
        tokio::spawn(async move {
            let mut busy = BTreeSet::new();
            let mut probe = tokio::task::JoinSet::new();
            let mut jobs = tokio::task::JoinSet::new();
            let mut pairing_jobs = tokio::task::JoinSet::new();
            let mut sweep = tokio::time::interval(Duration::from_secs(60));
            sweep.tick().await;
            let mut tick = tokio::time::interval(match net {
                Network::Memory(_) => Duration::from_millis(30),
                Network::Real(_) => Duration::from_secs(3),
            });
            // Both sides automatically maintain the connection. Only the smaller key
            // dials, so simultaneous opens share one authenticated session.
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    Some(Ok(id)) = jobs.join_next() => { busy.remove(&id); },
                    Some(_) = probe.join_next() => (),
                    Some(_) = pairing_jobs.join_next() => (),
                    _ = sweep.tick() => {
                        let _ = h.store.update(|d| Ok(((),d.prune().then_some(Event::GroupChanged)))).await;
                    }
                    Some((peer, link, pairing)) = rx.recv() => {
                        let d=h.store.data.lock().await;
                        let now=d.clock.now();
                        let retry=d.waiting.get(&peer).is_some_and(|w|w.expires<=now);
                        if pairing && (d.group.contains_key(&peer)||retry||d.invites.get(&peer).is_some_and(|a|a.live(now))) {
                            if pairing_jobs.len()>=16 {continue;}
                            let store=h.store.clone();
                            pairing_jobs.spawn(async move {
                                let _=timeout(Duration::from_secs(20),store.host_pair(peer,&link,lifetime)).await;
                            });
                            continue;
                        }
                        if pairing || !d.group.contains_key(&peer){
                            if let Some(status)=d.status_for(peer){link.reject(status);} else if pairing {link.reject(Response::Missing);}
                            continue;
                        }
                        if peer < h.store.id && busy.insert(peer) {
                            let h = h.clone();
                            jobs.spawn(async move {
                                h.session(peer, link).await;
                                peer
                            });
                        }
                    }
                    _ = tick.tick() => {
                        let d = h.store.data.lock().await;
                        // Always ask the pinned host for its decision first. This
                        // path is independent of the id order of member sessions.
                        if let Some(host)=d.asking {
                            if d.outgoing.is_some() && probe.is_empty(){
                                let store=h.store.clone();
                                let net=net.clone();
                                probe.spawn(async move {
                                    if let Ok(link)=net.dial(store.id,host,true).await {
                                        let _=timeout(Duration::from_secs(20),store.request_pair(host,&link,lifetime)).await;
                                        if let Some(status)=link.response(){let _=store.response(host,status).await;}
                                    }
                                });
                            }
                            continue;
                        }
                        // The larger key normally only listens. If it is the requester,
                        // it must still be able to receive a refusal from the host.
                        if let Some(host)=d.joined_via{
                            if host<h.store.id && d.group.contains_key(&host) && !busy.contains(&host) && probe.is_empty(){
                                let store=h.store.clone();let net=net.clone();
                                probe.spawn(async move {
                                    if let Ok(link)=net.dial(store.id,host,false).await{
                                        let _=timeout(Duration::from_secs(10),link.closed()).await;
                                        if let Some(status)=link.response(){let _=store.response(host,status).await;}
                                    }
                                });
                            }
                        }
                        for peer in d.group.keys().copied() {
                            if peer > h.store.id && busy.insert(peer) {
                                let h = h.clone();
                                let net = net.clone();
                                jobs.spawn(async move {
                                    if let Ok(link) = net.dial(h.store.id, peer,false).await {
                                        h.session(peer, link).await;
                                    }
                                    peer
                                });
                            }
                        }
                    }
                }
            }
        });
        Ok(Self {
            hub,
            incoming: Mutex::new(Queue {
                streams: queue,
                taken: None,
            }),
            _writer: writer,
        })
    }
    fn store(&self) -> &Store {
        &self.hub.store
    }
    pub fn id(&self) -> NodeId {
        self.store().id
    }
    /// Sign `message` for one purpose with this node's identity key. Check it
    /// with [`crate::verify`] and [`Node::id`].
    pub fn sign(&self, purpose: Purpose, message: &[u8]) -> [u8; SIGNATURE_BYTES] {
        signing::sign(&self.hub.key, purpose, message)
    }
    /// Subscribe before reading snapshots. On Lagged, read them again.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.store().events.subscribe()
    }
    /// All members including self, ordered by public key.
    pub async fn members(&self) -> Vec<Member> {
        self.store()
            .data
            .lock()
            .await
            .group
            .iter()
            .map(|(&id, name)| Member {
                id,
                name: name.clone(),
            })
            .collect()
    }
    /// Send this public value to the admitting node over the introduction channel.
    pub async fn identity(&self) -> Member {
        Member {
            id: self.id(),
            name: self.store().data.lock().await.group[&self.id()].clone(),
        }
    }
    /// Every maximal version, sorted by vector (lexicographic node id, counter).
    /// Empty means unknown; multiple means concurrent. No clock breaks ties.
    pub async fn read(&self, key: &Key) -> Vec<Record> {
        self.store().data.lock().await.records.read(key)
    }
    /// Snapshot for initial import and recovery after event receiver lag.
    pub async fn records(&self) -> Vec<Record> {
        self.store().data.lock().await.records.all().to_vec()
    }
    /// Commit progress (up to 1 MiB, item id up to 4096 bytes). Descends from
    /// every current head, including conflicts. Does not wait for network.
    pub async fn write(&self, item: &str, value: Vec<u8>) -> io::Result<Record> {
        self.commit(item, value, None, None, None)
            .await?
            .ok_or_else(invalid)
    }
    /// Resolve only the exact snapshot returned by read. None means stale:
    /// read again rather than silently superseding a concurrent turn.
    /// An empty expectation succeeds only if the key still has no heads.
    pub async fn write_if(
        &self,
        item: &str,
        value: Vec<u8>,
        shown: &[Record],
    ) -> io::Result<Option<Record>> {
        self.commit(item, value, Some((shown.to_vec(), true)), None, None)
            .await
    }
    /// Supersede only the selected current heads, in any order. Other heads
    /// survive. None means a selected record is stale. With no parents,
    /// supersede nothing: add an independent head beside every existing head,
    /// or create the first head if there are none. Use write to replace all.
    pub async fn write_from(
        &self,
        item: &str,
        value: Vec<u8>,
        parents: &[Record],
    ) -> io::Result<Option<Record>> {
        self.commit(item, value, Some((parents.to_vec(), false)), None, None)
            .await
    }
    /// As write_if (`exact`) or write_from, and also None when `blocker` has
    /// any head at commit time. The check and the write happen under one
    /// lock, so a guard record that arrives after the caller's read cannot be
    /// overtaken by a write built from that read.
    pub async fn write_unless(
        &self,
        item: &str,
        value: Vec<u8>,
        parents: &[Record],
        exact: bool,
        blocker: &Key,
    ) -> io::Result<Option<Record>> {
        let shown = Some((parents.to_vec(), exact));
        let any: Blocks = Box::new(|heads: &[Record], _: &[NodeId]| !heads.is_empty());
        self.commit(
            item,
            value,
            shown,
            Some((blocker.clone(), any, Check::WithHeads)),
            None,
        )
        .await
    }
    /// As [`Node::write_unless`], but `blocker` stops the write only when
    /// `blocks(heads, members)` is true at commit time. `members` are the
    /// current group member IDs, this node included. `blocks` runs under the
    /// store lock: keep it pure and bounded, with no I/O and no awaiting.
    pub async fn write_unless_valid(
        &self,
        item: &str,
        value: Vec<u8>,
        parents: &[Record],
        exact: bool,
        blocker: &Key,
        blocks: impl Fn(&[Record], &[NodeId]) -> bool + Send + 'static,
    ) -> io::Result<Option<Record>> {
        let shown = Some((parents.to_vec(), exact));
        self.commit(
            item,
            value,
            shown,
            Some((blocker.clone(), Box::new(blocks), Check::WithHeads)),
            None,
        )
        .await
    }
    /// As `write_unless_valid`, and the write stores `receipt` in the same
    /// save: after a crash `receipt(receipt)` tells that this write was
    /// committed, whatever records have dominated it since. The caller
    /// removes the receipt with `drop_receipt` once its own follow-up is
    /// durable.
    #[allow(clippy::too_many_arguments)]
    pub async fn write_unless_valid_receipted(
        &self,
        item: &str,
        value: Vec<u8>,
        parents: &[Record],
        exact: bool,
        blocker: &Key,
        blocks: impl Fn(&[Record], &[NodeId]) -> bool + Send + 'static,
        receipt: &str,
    ) -> io::Result<Option<Record>> {
        let shown = Some((parents.to_vec(), exact));
        self.commit(
            item,
            value,
            shown,
            Some((blocker.clone(), Box::new(blocks), Check::WithHeads)),
            Some(receipt.to_owned()),
        )
        .await
    }
    /// As `write_unless_valid_receipted` (with no receipt when None), but
    /// `blocks(heads, members)` runs on every commit, also when `blocker`
    /// has no heads: under the store lock it can refuse a write built for
    /// another member set than the group has now. Keep it pure and bounded.
    #[allow(clippy::too_many_arguments)]
    pub async fn write_checked(
        &self,
        item: &str,
        value: Vec<u8>,
        parents: &[Record],
        exact: bool,
        blocker: &Key,
        blocks: impl Fn(&[Record], &[NodeId]) -> bool + Send + 'static,
        receipt: Option<&str>,
    ) -> io::Result<Option<Record>> {
        let shown = Some((parents.to_vec(), exact));
        self.commit(
            item,
            value,
            shown,
            Some((blocker.clone(), Box::new(blocks), Check::Always)),
            receipt.map(str::to_owned),
        )
        .await
    }
    /// Every local receipt starting with `prefix`, for a caller's scoped
    /// cleanup of receipts it no longer needs.
    pub async fn receipts(&self, prefix: &str) -> Vec<String> {
        self.store()
            .data
            .lock()
            .await
            .receipts
            .iter()
            .filter(|r| r.starts_with(prefix))
            .cloned()
            .collect()
    }
    /// True while a write committed with `receipt` has not been dropped.
    pub async fn receipt(&self, receipt: &str) -> bool {
        self.store().data.lock().await.receipts.contains(receipt)
    }
    /// Forget `receipt`. `item` is the progress item it was written for:
    /// its listeners hear of the change.
    pub async fn drop_receipt(&self, item: &str, receipt: &str) -> io::Result<()> {
        let key = Key::Progress(item.into());
        let receipt = receipt.to_owned();
        self.store()
            .update(move |d| {
                let event = d
                    .receipts
                    .remove(&receipt)
                    .then_some(Event::RecordChanged(key));
                Ok(((), event))
            })
            .await
    }
    async fn commit(
        &self,
        item: &str,
        value: Vec<u8>,
        shown: Option<(Vec<Record>, bool)>,
        blocker: Option<(Key, Blocks, Check)>,
        receipt: Option<String>,
    ) -> io::Result<Option<Record>> {
        if item.is_empty() || item.len() > 4096 || value.len() > 1024 * 1024 {
            return Err(invalid());
        }
        let key = Key::Progress(item.into());
        let id = self.id();
        self.store()
            .update(move |d| {
                if let Some((key, blocks, check)) = &blocker {
                    let heads = d.records.read(key);
                    if !heads.is_empty() || *check == Check::Always {
                        let members: Vec<NodeId> = d.group.keys().copied().collect();
                        if blocks(&heads, &members) {
                            return Ok((None, None));
                        }
                    }
                }
                let parents = if let Some((ref heads, exact)) = shown {
                    let held = d.records.read(&key);
                    if (exact && heads != &held) || heads.iter().any(|r| !held.contains(r)) {
                        return Ok((None, None));
                    }
                    Some(heads.as_slice())
                } else {
                    None
                };
                let r = d.records.write_from(id, key.clone(), value, parents)?;
                if let Some(receipt) = receipt {
                    d.receipts.insert(receipt);
                }
                Ok((Some(r), Some(Event::RecordChanged(key))))
            })
            .await
    }
    /// Total delta frames sent since open (not summaries or pairing bootstrap).
    pub fn records_sent(&self) -> u64 {
        self.store().sent.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub async fn rename(&self, name: &str) -> io::Result<()> {
        validate(name)?;
        let id = self.id();
        let name = name.to_owned();
        self.store()
            .update(move |d| {
                d.records
                    .write(id, Key::Membership(id), name.into_bytes())?;
                Ok(((), Some(Event::GroupChanged)))
            })
            .await
    }
    /// HTTP introduction: allow a bounded pairing exchange, not admission.
    /// Return only this node's id. No code exists until both nonces are verified.
    pub async fn introduce(&self, member: Member) -> io::Result<()> {
        validate(&member.name)?;
        let peer = member.id;
        let lifetime = self.hub.lifetime;
        self.store()
            .update(move |d| {
                if d.asking.is_some() || d.group.contains_key(&peer) {
                    return Err(invalid());
                }
                let now = d.clock.now();
                if d.waiting.get(&peer).is_some_and(|w| w.expires > now)
                    || d.invites.get(&peer).is_some_and(|a| a.live(now))
                {
                    return Ok(((), None));
                }
                d.reserve_invite(peer, lifetime)?;
                Ok(((), Some(Event::GroupChanged)))
            })
            .await
    }
    /// Group-wide pending requests. The code always uses the introducing
    /// member's key. Pass the displayed snapshot to admit or refuse.
    pub async fn waiting(&self) -> Vec<Waiting> {
        let d = self.store().data.lock().await;
        let now = d.clock.now();
        d.waiting
            .values()
            .filter(|w| w.expires > now)
            .cloned()
            .collect()
    }
    /// Pin the trusted HTTP host and await the authenticated six digits. A
    /// timeout by the caller does not cancel the durable attempt. Retry the
    /// same host or watch GroupChanged and read join_code. Lifetime: 10 min.
    /// If a previous approval wins the race, returns AlreadyExists: read
    /// join_state again instead of displaying a new code.
    /// NotFound means repeat the HTTP introduction and verify the same host
    /// id before asking again. PermissionDenied is not an automatic retry.
    pub async fn ask(&self, host: NodeId) -> io::Result<String> {
        let me = self.id();
        let mut events = self.events();
        let lifetime = self.hub.lifetime;
        self.store()
            .update(move |d| {
                if me == host || d.group.len() != 1 || d.asking.is_some_and(|id| id != host) {
                    return Err(invalid());
                }
                let now = d.clock.now();
                if let Some(a) = &d.outgoing {
                    if a.live(now) || d.renew {
                        return Ok(((), None));
                    }
                    // Preserve the completed proof until the host tells us
                    // that the request is still open, not already approved.
                    d.renew = true;
                    return Ok(((), Some(Event::GroupChanged)));
                }
                d.asking = Some(host);
                d.response = None;
                d.joined_via = None;
                d.outgoing = Some(Attempt::fresh(lifetime, now));
                Ok(((), Some(Event::GroupChanged)))
            })
            .await?;
        loop {
            if let Some(code) = self.join_code().await {
                return Ok(code);
            }
            {
                let d = self.store().data.lock().await;
                let now = d.clock.now();
                if d.group.contains_key(&host) {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                if d.response == Some(Response::Missing)
                    || d.outgoing
                        .as_ref()
                        .is_some_and(|a| !a.live(now) && a.proof.is_none() && !d.renew)
                {
                    return Err(io::ErrorKind::NotFound.into());
                }
                if !d.renew && !d.outgoing.as_ref().is_some_and(|a| a.live(now)) {
                    return Err(denied());
                }
            }
            let _ = timeout(Duration::from_secs(1), events.recv()).await;
        }
    }
    /// The confirmed six digits for this attempt, also after a restart.
    pub async fn join_code(&self) -> Option<String> {
        let d = self.store().data.lock().await;
        if d.response != Some(Response::Waiting) {
            return None;
        }
        Some(
            d.outgoing
                .as_ref()
                .filter(|a| a.live(d.clock.now()))?
                .proof
                .as_ref()?
                .code
                .clone(),
        )
    }
    /// Read after Event::GroupChanged. Offline is not a refusal. To retry a
    /// refusal, introduce again before calling ask with the host's id.
    /// Expiry is time-based: poll on the UI timer too. Only Expired may be
    /// retried automatically. A later authenticated refusal takes priority.
    pub async fn join_state(&self) -> JoinState {
        let d = self.store().data.lock().await;
        if d.asking.is_some() {
            if d.outgoing.as_ref().is_some_and(|a| !a.live(d.clock.now())) {
                return JoinState::Expired;
            }
            match d.response {
                None => JoinState::Asking,
                Some(Response::Waiting) => JoinState::Waiting,
                Some(Response::Refused) => JoinState::Refused,
                Some(Response::Missing) => JoinState::Expired,
            }
        } else if d.group.len() > 1 {
            JoinState::Joined
        } else {
            JoinState::Standalone
        }
    }
    /// Pinned host, including after refusal. Use join_state to distinguish.
    pub async fn asking(&self) -> Option<NodeId> {
        self.store().data.lock().await.asking
    }
    /// Confirm exactly the entry displayed. An expired, replaced or already
    /// resolved request returns InvalidInput, even for the same public key.
    pub async fn admit(&self, shown: &Waiting) -> io::Result<()> {
        self.decide(shown, true).await
    }
    /// Refuse only the authenticated attempt displayed. Like admit, returns
    /// InvalidInput without writing if the snapshot expired or was superseded.
    pub async fn refuse(&self, shown: &Waiting) -> io::Result<()> {
        self.decide(shown, false).await
    }
    async fn decide(&self, shown: &Waiting, approve: bool) -> io::Result<()> {
        let shown = shown.clone();
        let id = shown.member.id;
        let me = self.id();
        self.store()
            .update(move |d| {
                if d.asking.is_some() {
                    return Err(invalid());
                }
                if shown.expires <= d.clock.now() || d.waiting.get(&id) != Some(&shown) {
                    return Err(invalid());
                }
                let value = if approve {
                    shown.member.name.into_bytes()
                } else {
                    Vec::new()
                };
                d.records.write(me, Key::Request(id), Vec::new())?;
                d.records.write(me, Key::Membership(id), value)?;
                Ok(((), Some(Event::GroupChanged)))
            })
            .await
    }
    /// Revoke a current member only. Use refuse for a waiting request.
    pub async fn remove(&self, id: NodeId) -> io::Result<()> {
        let me = self.id();
        if id == self.id() {
            return Err(invalid());
        }
        self.store()
            .update(move |d| {
                if !d.group.contains_key(&id) {
                    return Err(invalid());
                }
                d.records.write(me, Key::Request(id), Vec::new())?;
                d.records.write(me, Key::Membership(id), Vec::new())?;
                Ok(((), Some(Event::GroupChanged)))
            })
            .await?;
        self.hub.revoke().await;
        Ok(())
    }
    pub async fn reachable(&self, id: NodeId) -> bool {
        self.hub.online.lock().await.contains_key(&id)
    }
    /// Wait for the shared connection; fails immediately for nonmembers. Apply
    /// a caller timeout: an offline member can remain offline indefinitely.
    pub async fn connect(&self, id: NodeId) -> io::Result<()> {
        let mut events = self.events();
        loop {
            if id == self.id() || !self.store().data.lock().await.group.contains_key(&id) {
                return Err(denied());
            }
            if self.reachable(id).await {
                return Ok(());
            }
            let _ = events.recv().await;
        }
    }
    /// Open a fresh byte stream on an existing connection. Independent streams
    /// can complete in any order. Internal record sync uses a private channel.
    pub async fn stream(&self, id: NodeId, channel: Channel) -> io::Result<Stream> {
        if !self.store().data.lock().await.group.contains_key(&id) {
            return Err(denied());
        }
        let link = self
            .hub
            .online
            .lock()
            .await
            .get(&id)
            .cloned()
            .ok_or_else(offline)?;
        let mut s = link.stream(true).await?;
        s.send.write_u8(channel as u8).await?;
        Ok(s)
    }
    /// Accept streams from all authenticated sessions. Dispatch independently;
    /// do not wait for an entire request before accepting the next one.
    /// Cancel safe: a stream taken off the queue by an `accept` that is
    /// dropped (a `select!` that completed another branch) stays parked, and
    /// the next `accept` rechecks its peer's membership then: it returns the
    /// stream while the peer is a member, and drops it (closed unanswered)
    /// if the peer was removed meanwhile. It is never lost while its peer is
    /// a member.
    pub async fn accept(&self) -> io::Result<Incoming> {
        let mut queue = self.incoming.lock().await;
        loop {
            if queue.taken.is_none() {
                queue.taken = Some(queue.streams.recv().await.ok_or_else(offline)?);
            }
            let peer = queue.taken.as_ref().map(|incoming| incoming.peer);
            let member = match peer {
                Some(peer) => self.store().data.lock().await.group.contains_key(&peer),
                None => false,
            };
            let incoming = queue.taken.take();
            if let Some(incoming) = incoming.filter(|_| member) {
                return Ok(incoming);
            }
        }
    }
}
impl Hub {
    async fn revoke(&self) {
        let d = self.store.data.lock().await;
        for (&peer, link) in self.online.lock().await.iter() {
            if !d.group.contains_key(&peer) {
                link.close()
            }
        }
    }
    async fn handshake(&self, peer: NodeId, link: &Link) -> io::Result<Stream> {
        if !self.store.data.lock().await.group.contains_key(&peer) {
            return Err(denied());
        }
        let mut s = link.stream(self.store.id < peer).await?;
        s.send.write_u8(0).await?;
        if s.recv.read_u8().await? != 0 {
            return Err(denied());
        }
        Ok(s)
    }
    async fn session(&self, peer: NodeId, link: Link) {
        let Ok(Ok(control)) = timeout(Duration::from_secs(30), self.handshake(peer, &link)).await
        else {
            if let Some(status) = link.response() {
                let _ = self.store.response(peer, status).await;
            }
            return;
        };
        let link = Arc::new(link);
        {
            let d = self.store.data.lock().await;
            if !d.group.contains_key(&peer) {
                return;
            }
            self.online.lock().await.insert(peer, link.clone());
            let _ = self.store.events.send(Event::Reachable(peer));
        }
        tokio::select! {
            _ = link.closed() => (),
            _ = self.dispatch(peer,&link) => (),
            _ = crate::sync::sync(&self.store,peer,control) => (),
            _ = self.revoked(peer) => (),
        }
        link.close();
        self.online.lock().await.remove(&peer);
        let _ = self.store.events.send(Event::Unreachable(peer));
    }
    async fn revoked(&self, peer: NodeId) {
        let mut changes = self.store.events.subscribe();
        while self.store.data.lock().await.group.contains_key(&peer) {
            let _ = changes.recv().await;
        }
    }
    async fn dispatch(&self, peer: NodeId, link: &Link) -> io::Result<()> {
        loop {
            let mut stream = link.stream(false).await?;
            let channel = match stream.recv.read_u8().await? {
                1 => Channel::Rpc,
                2 => Channel::Content,
                3 => Channel::Records,
                4 => Channel::Upload,
                // A newer peer's channel: drop the stream unanswered and
                // keep the session, so one new feature never cuts a link.
                _ => continue,
            };
            self.incoming
                .send(Incoming {
                    peer,
                    channel,
                    stream,
                })
                .await
                .map_err(|_| offline())?;
        }
    }
}

#[cfg(test)]
mod accept;
#[cfg(test)]
mod restart;
