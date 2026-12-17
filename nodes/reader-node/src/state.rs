use crate::{
    clock::Clock,
    records::{Key, Records},
    NodeId,
};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{broadcast, Mutex};

/// Public introduction payload. Names are display labels only; use id for all decisions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Member {
    pub id: NodeId,
    pub name: String,
}
/// A completed authenticated attempt. Save this exact snapshot with the
/// displayed code for `Node::admit`; do not look it up again by identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub member: Member,
    pub code: String,
    pub(crate) session: [u8; 32],
    pub(crate) expires: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Reachable(NodeId),
    Unreachable(NodeId),
    Waiting(Waiting),
    GroupChanged,
    /// Local or received progress committed. Re-read all heads of this key.
    RecordChanged(Key),
}

pub(crate) fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}
pub(crate) fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
pub(crate) fn validate(name: &str) -> io::Result<()> {
    if name.trim().is_empty() || name.len() > 256 || name.contains(char::is_control) {
        Err(invalid())
    } else {
        Ok(())
    }
}

/// Requester view. Asking means no authenticated answer yet, Waiting means
/// the host has confirmed a pending request. Refused includes later removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinState {
    Standalone,
    Asking,
    Waiting,
    Refused,
    /// No negative decision. A caller may initiate a fresh attempt.
    Expired,
    Joined,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Response {
    Missing,
    Waiting,
    Refused,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Attempt {
    pub nonce: [u8; 32],
    pub pinned: Option<[u8; 32]>,
    pub proof: Option<Waiting>,
    pub expires: u64,
}
impl Attempt {
    pub fn fresh(lifetime: u64, now: u64) -> Self {
        Self {
            nonce: iroh::SecretKey::generate().to_bytes(),
            pinned: None,
            proof: None,
            expires: now + lifetime,
        }
    }
    pub fn live(&self, now: u64) -> bool {
        now < self.expires
    }
}
pub(crate) type Group = BTreeMap<NodeId, String>;
#[derive(Clone, Serialize, Deserialize, Default)]
pub(crate) struct Data {
    #[serde(skip)]
    pub group: Group,
    pub records: Records,
    pub asking: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Response>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_via: Option<NodeId>,
    #[serde(skip)]
    pub waiting: BTreeMap<NodeId, Waiting>,
    #[serde(default)]
    pub invites: BTreeMap<NodeId, Attempt>,
    #[serde(default)]
    pub outgoing: Option<Attempt>,
    #[serde(skip)]
    pub renew: bool,
    #[serde(skip)]
    pub clock: Clock,
    /// Local-only receipts of writes committed with one (`Node::receipt`):
    /// stored in the same save as the record, so a caller can tell after a
    /// crash that its write was committed, even once newer records dominate
    /// it. Never synced.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub receipts: std::collections::BTreeSet<String>,
}
impl Data {
    pub fn reserve_invite(&mut self, peer: NodeId, lifetime: u64) -> io::Result<Attempt> {
        let now = self.clock.now();
        self.invites.retain(|_, a| a.live(now));
        let live = self.waiting.values().filter(|w| w.expires > now).count();
        if self.invites.len() + live >= 128 {
            return Err(invalid());
        }
        let fresh = Attempt::fresh(lifetime, now);
        self.invites.insert(peer, fresh.clone());
        Ok(fresh)
    }
    // Allow renewal for one hour after expiry. Never discard a decision.
    pub fn prune(&mut self) -> bool {
        let count = self.invites.len();
        let now = self.clock.now();
        self.invites.retain(|_, a| a.live(now));
        let cutoff = now.saturating_sub(3600);
        let removed = self.records.prune_requests(|bytes| {
            serde_json::from_slice::<Waiting>(bytes).is_ok_and(|w| w.expires <= cutoff)
        });
        removed || count != self.invites.len()
    }

    // A request is not an access decision. A concurrent removal wins over
    // an approval. A closed request wins over a concurrent stale copy.
    pub fn project(&mut self) -> io::Result<()> {
        self.group.clear();
        self.waiting.clear();
        let mut closed = std::collections::BTreeSet::new();
        for record in self.records.all() {
            if let Key::Request(id) = record.key {
                if record.value.is_empty() {
                    closed.insert(id);
                    continue;
                }
                let w: Waiting = serde_json::from_slice(&record.value)?;
                validate(&w.member.name)?;
                if w.member.id != id {
                    return Err(invalid());
                }
                // Retain the latest request internally even after expiry. This
                // lets a late refusal close it, including after a restart.
                self.waiting.entry(id).or_insert(w);
            } else if let Key::Membership(id) = record.key {
                // Ignore unverified requests from the old combined register.
                if record.value.first() == Some(&0xff) {
                    continue;
                }
                let name = String::from_utf8(record.value.clone()).map_err(|_| invalid())?;
                if !name.is_empty() {
                    validate(&name)?;
                }
                if name.is_empty() || !self.group.contains_key(&id) {
                    self.group.insert(id, name);
                }
            }
        }
        self.group.retain(|_, name| !name.is_empty());
        self.waiting
            .retain(|id, _| !self.group.contains_key(id) && !closed.contains(id));
        Ok(())
    }
    pub fn status_for(&self, peer: NodeId) -> Option<Response> {
        if let Some(w) = self.waiting.get(&peer) {
            (w.expires > self.clock.now()).then_some(Response::Waiting)
        } else if self
            .records
            .all()
            .iter()
            .any(|r| r.key == Key::Membership(peer) && r.value.is_empty())
        {
            Some(Response::Refused)
        } else {
            None
        }
    }
}
// Only Node owns the directory lock. A blocking commit may outlive Node;
// keep the key inode locked until that commit is durable. The next opener
// can then distinguish a draining commit from a second live node.
pub(crate) struct Writer {
    _directory: fs::File,
    _commits: Arc<fs::File>,
}
#[derive(Clone)]
pub(crate) struct Store {
    pub id: NodeId,
    root: PathBuf,
    writer: std::sync::Weak<fs::File>,
    pub data: Arc<Mutex<Data>>,
    pub events: broadcast::Sender<Event>,
    pub sent: Arc<std::sync::atomic::AtomicU64>,
    /// The same clock as `Data::clock`, for checks outside the store lock.
    pub clock: Clock,
}
fn save(root: &Path, data: &Data) -> io::Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(root)?;
    // JSON emits each delimiter and byte value separately. Batch those tiny
    // writes, and surface flush errors before syncing or replacing the file.
    {
        let mut out = io::BufWriter::new(&mut f);
        serde_json::to_writer(&mut out, data)?;
        out.flush()?;
    }
    f.as_file().sync_all()?;
    f.persist(root.join("state.json"))?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}
impl Store {
    pub async fn load(
        root: PathBuf,
        name: String,
        clock: Clock,
    ) -> io::Result<(Self, SecretKey, Writer)> {
        tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&root)?;
            let directory = fs::File::open(&root)?;
            directory.try_lock().map_err(|e| match e {
                fs::TryLockError::WouldBlock => io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "node directory already open for writing",
                ),
                fs::TryLockError::Error(e) => e,
            })?;
            let path = root.join("key");
            let state = root.join("state.json");
            let key = match fs::read(&path) {
                Ok(bytes) => SecretKey::from_bytes(&bytes.try_into().map_err(|_| invalid())?),
                Err(e) if e.kind() == io::ErrorKind::NotFound && !state.try_exists()? => {
                    let key = SecretKey::generate();
                    let mut f = tempfile::NamedTempFile::new_in(&root)?;
                    f.write_all(&key.to_bytes())?;
                    f.as_file().sync_all()?;
                    f.persist_noclobber(&path)?;
                    directory.sync_all()?;
                    key
                }
                Err(e) => return Err(e),
            };
            // Wait on the blocking pool, never on the thread dropping Node.
            let writer = Arc::new(fs::File::open(path)?);
            writer.lock()?;
            let id = key.public();
            let mut data: Data = if state.try_exists()? {
                serde_json::from_slice(&fs::read(state)?)?
            } else {
                validate(&name)?;
                let mut data = Data::default();
                data.records
                    .write(id, Key::Membership(id), name.into_bytes())?;
                save(&root, &data)?;
                data
            };
            data.clock = clock.clone();
            if data.outgoing.is_none() && data.response == Some(Response::Waiting) {
                data.response = None;
            }
            let pruned = data.prune();
            data.project()?;
            if !data.group.contains_key(&id) {
                return Err(invalid());
            }
            if pruned {
                save(&root, &data)?;
            }
            Ok((
                Self {
                    id,
                    root,
                    writer: Arc::downgrade(&writer),
                    data: Arc::new(Mutex::new(data)),
                    events: broadcast::channel(256).0,
                    sent: Default::default(),
                    clock,
                },
                key,
                Writer {
                    _directory: directory,
                    _commits: writer,
                },
            ))
        })
        .await?
    }
    pub async fn response(&self, host: NodeId, response: Response) -> io::Result<()> {
        let me = self.id;
        self.update(move |d| {
            if d.asking == Some(host) {
                if response == Response::Waiting
                    && !d
                        .outgoing
                        .as_ref()
                        .is_some_and(|a| a.live(d.clock.now()) && a.proof.is_some())
                {
                    return Ok(((), None));
                }
                if d.response == Some(response) {
                    return Ok(((), None));
                }
            } else if response == Response::Refused
                && d.joined_via == Some(host)
                && d.group.contains_key(&host)
            {
                // Removal: stop trusting the old group. Keep identity and progress.
                let name = d.group[&me].clone();
                d.records.replace_group(Records::default())?;
                d.records
                    .write(me, Key::Membership(me), name.into_bytes())?;
                d.asking = Some(host);
                d.joined_via = None;
            } else {
                return Ok(((), None));
            }
            if matches!(response, Response::Refused | Response::Missing) {
                d.outgoing = None;
                d.renew = false;
            }
            d.response = Some(response);
            Ok(((), Some(Event::GroupChanged)))
        })
        .await
    }
    // The blocking task owns the lock through publication, even if the caller is cancelled.
    pub async fn update<T: Send + 'static>(
        &self,
        change: impl FnOnce(&mut Data) -> io::Result<(T, Option<Event>)> + Send + 'static,
    ) -> io::Result<T> {
        let mut current = self.data.clone().lock_owned().await;
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _lease = store.writer.upgrade().ok_or(io::ErrorKind::NotConnected)?;
            let mut next = current.clone();
            let (result, event) = change(&mut next)?;
            if let Some(event) = event {
                if matches!(event, Event::GroupChanged) {
                    next.prune();
                    next.project()?;
                    if !next.group.contains_key(&store.id) {
                        return Err(denied());
                    }
                }
                save(&store.root, &next)?;
                if matches!(event, Event::GroupChanged) {
                    for (&id, w) in &next.waiting {
                        if w.expires > next.clock.now() && current.waiting.get(&id) != Some(w) {
                            let _ = store.events.send(Event::Waiting(w.clone()));
                        }
                    }
                }
                *current = next;
                let _ = store.events.send(event);
            }
            Ok(result)
        })
        .await?
    }
}
