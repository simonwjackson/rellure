//! A real member node whose mirror replies are configured per item, so
//! tests can make it truncate, stall, oversend or mislabel a reply.
use super::*;
use comics_server::mirror::{proof, Entry};
use reader_node::Incoming;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Clone)]
pub(super) enum Reply {
    Full(Vec<u8>),
    /// Send only the first `n` bytes on the first request, then close.
    TruncateOnce(Vec<u8>, usize),
    /// Declare and send one byte more than the entry says.
    Oversend(Vec<u8>),
    /// Send the header, then nothing.
    Stall(Vec<u8>),
    /// Send `chunk` bytes, then wait `pause`, until the end.
    Slow(Vec<u8>, usize, Duration),
    /// Send the first `at` bytes, then wait for the gate to open.
    Gate(Vec<u8>, usize, Arc<tokio::sync::Notify>),
    /// Answer with this status and no body, as for a version no longer held.
    Status(u16),
}

/// How the member answers index requests.
#[derive(Clone, Copy, Default)]
pub(super) enum Listing {
    /// Every entry in one reply, whatever the request asks.
    #[default]
    Whole,
    /// Pages of at most this many entries, ordered by ID, with a cursor.
    Paged(usize),
    /// Send the status, the length and part of the body, then nothing.
    Stall,
    /// Always the first entry, with a cursor that never moves.
    Loop,
    /// The first page of this many entries, then 500 for every later page.
    BreakAfter(usize),
    /// Close the first index request without a reply, as a stream cut just
    /// after a join does; then answer as `Whole`.
    FailOnce,
}

pub(super) struct Member {
    pub(super) node: Arc<Node>,
    pub(super) index: Mutex<Vec<Value>>,
    pub(super) listing: Mutex<Listing>,
    /// Wait this long before each index page.
    pub(super) index_delay: Mutex<Duration>,
    /// Wait this long before each proof reply.
    pub(super) proof_delay: Mutex<Duration>,
    replies: Mutex<HashMap<String, Reply>>,
    /// The origin's proof for each offered item, as a `digest/` reply.
    proofs: Mutex<HashMap<String, Vec<u8>>>,
    log: Mutex<Vec<String>>,
}

pub(super) fn cbz(fill: u8, len: usize) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.resize(len, fill);
    bytes
}

pub(super) fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

impl Member {
    pub(super) async fn join(dir: &Path, net: &InMemoryNetwork, server: &Server) -> Arc<Self> {
        Self::join_as(dir, "member", net, server).await
    }

    /// A second member needs its own folder.
    pub(super) async fn join_as(
        dir: &Path,
        name: &str,
        net: &InMemoryNetwork,
        server: &Server,
    ) -> Arc<Self> {
        let member = Self::open(dir, name, net).await;
        member.pair(server).await;
        member
    }

    /// A member that answers but has not joined yet, so a test can set its
    /// index before the server's first request.
    pub(super) async fn open(dir: &Path, name: &str, net: &InMemoryNetwork) -> Arc<Self> {
        let node = Arc::new(
            Node::open(dir.join(name), "Member", Some(net.clone()))
                .await
                .unwrap(),
        );
        let member = Arc::new(Self {
            node,
            index: Mutex::default(),
            listing: Mutex::default(),
            index_delay: Mutex::default(),
            proof_delay: Mutex::default(),
            replies: Mutex::default(),
            proofs: Mutex::default(),
            log: Mutex::default(),
        });
        let serving = member.clone();
        tokio::spawn(async move {
            while let Ok(incoming) = serving.node.accept().await {
                let member = serving.clone();
                tokio::spawn(async move { member.answer(incoming).await });
            }
        });
        member
    }

    pub(super) async fn pair(&self, server: &Server) {
        progress::pair(server, &self.node).await;
    }

    pub(super) fn offer(&self, id: &str, name: &str, bytes: &[u8], digest: String, reply: Reply) {
        self.relay(&self.node.clone(), id, name, bytes, digest, reply);
    }

    /// Offer a version whose origin is another node, with that origin's
    /// proof. An existing entry for the same ID is replaced, as a corrected
    /// index would.
    pub(super) fn relay(
        &self,
        origin: &Node,
        id: &str,
        name: &str,
        bytes: &[u8],
        digest: String,
        reply: Reply,
    ) {
        self.put(
            &origin.id().to_string(),
            Some(origin),
            id,
            name,
            bytes,
            digest,
            reply,
        );
    }

    /// Offer a version that names `origin` but carries no proof from it: the
    /// member answers the proof request with 404, as a relay that only
    /// repeats a claim would.
    pub(super) fn claim(
        &self,
        origin: &str,
        id: &str,
        name: &str,
        bytes: &[u8],
        digest: String,
        reply: Reply,
    ) {
        self.put(origin, None, id, name, bytes, digest, reply);
    }

    #[allow(clippy::too_many_arguments)]
    fn put(
        &self,
        origin: &str,
        signer: Option<&Node>,
        id: &str,
        name: &str,
        bytes: &[u8],
        digest: String,
        reply: Reply,
    ) {
        let offered = json!({
            "origin": origin, "id": id, "kind": "cbz", "name": name,
            "bytes": bytes.len(), "modifiedSecs": 1_700_000_000, "modifiedNanos": 0,
            "generation": format!("v3-{:x}", bytes.len()), "digest": digest,
        });
        // An entry the receiver must refuse as invalid gets no proof.
        let mut proofs = self.proofs.lock().unwrap();
        proofs.remove(id);
        if let (Some(origin), Ok(entry)) =
            (signer, serde_json::from_value::<Entry>(offered.clone()))
        {
            if entry.validate(u64::MAX).is_ok() {
                let proof = proof::sign(origin, &entry, &digest);
                proofs.insert(id.to_owned(), serde_json::to_vec(&proof).unwrap());
            }
        }
        let mut index = self.index.lock().unwrap();
        index.retain(|e| e["id"] != id);
        index.push(offered);
        self.replies.lock().unwrap().insert(id.to_owned(), reply);
    }

    fn listing(&self, path: &str) -> Option<Value> {
        let index = self.index.lock().unwrap().clone();
        let query = path.split_once('?').map_or("", |(_, q)| q);
        let after = query
            .split('&')
            .find_map(|p| p.strip_prefix("after="))
            .unwrap_or("");
        match *self.listing.lock().unwrap() {
            Listing::Whole | Listing::FailOnce => Some(json!({ "items": index })),
            Listing::Stall => None,
            Listing::Loop => Some(json!({ "items": [index[0]], "next": index[0]["id"] })),
            Listing::BreakAfter(_) if !after.is_empty() => None,
            Listing::Paged(size) | Listing::BreakAfter(size) => {
                let mut items: Vec<Value> = index
                    .into_iter()
                    .filter(|e| e["id"].as_str().unwrap() > after)
                    .collect();
                items.sort_by(|l, r| l["id"].as_str().cmp(&r["id"].as_str()));
                let more = items.len() > size;
                items.truncate(size);
                let next = items.last().filter(|_| more).map(|e| e["id"].clone());
                Some(json!({ "items": items, "next": next }))
            }
        }
    }

    pub(super) fn requests(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    async fn answer(&self, mut incoming: Incoming) {
        let s = &mut incoming.stream;
        let mut path = vec![0; s.recv.read_u32().await.unwrap() as usize];
        s.recv.read_exact(&mut path).await.unwrap();
        let path = String::from_utf8(path).unwrap();
        self.log.lock().unwrap().push(path.clone());
        if path.starts_with("mirror/v1/index") {
            let delay = *self.index_delay.lock().unwrap();
            sleep(delay).await;
            {
                let mut listing = self.listing.lock().unwrap();
                if matches!(*listing, Listing::FailOnce) {
                    *listing = Listing::Whole;
                    return;
                }
            }
            let broken = matches!(*self.listing.lock().unwrap(), Listing::BreakAfter(_));
            let Some(listing) = self.listing(&path) else {
                if broken {
                    s.send.write_u16(500).await.unwrap();
                    s.send.write_u64(0).await.unwrap();
                    return;
                }
                s.send.write_u16(200).await.unwrap();
                s.send.write_u64(1_000).await.unwrap();
                s.send.write_all(b"{\"items\":[").await.unwrap();
                sleep(Duration::from_secs(150)).await;
                return;
            };
            let body = serde_json::to_vec(&listing).unwrap();
            // A requester that left, for example a server stopped for a
            // restart, is not this member's failure.
            let _ = s.send.write_u16(200).await;
            let _ = s.send.write_u64(body.len() as u64).await;
            let _ = s.send.write_all(&body).await;
            return;
        }
        let id = path
            .split('/')
            .nth(3)
            .and_then(|r| r.split('?').next())
            .unwrap_or("");
        if path.contains("/digest/") {
            let delay = *self.proof_delay.lock().unwrap();
            sleep(delay).await;
            let proof = self.proofs.lock().unwrap().get(id).cloned();
            let (status, body) = proof.map_or((404, vec![]), |p| (200, p));
            s.send.write_u16(status).await.unwrap();
            s.send.write_u64(body.len() as u64).await.unwrap();
            s.send.write_all(&body).await.unwrap();
            return;
        }
        let offset: usize = path.rsplit("offset=").next().unwrap().parse().unwrap_or(0);
        let reply = self.replies.lock().unwrap().get(id).cloned();
        let Some(reply) = reply.filter(|_| path.contains("/original/")) else {
            s.send.write_u16(404).await.unwrap();
            s.send.write_u64(0).await.unwrap();
            return;
        };
        if let Reply::Status(status) = reply {
            s.send.write_u16(status).await.unwrap();
            s.send.write_u64(0).await.unwrap();
            return;
        }
        let send = |bytes: &[u8]| bytes[offset..].to_vec();
        let (declared, body) = match &reply {
            Reply::Full(b) => (b.len() - offset, send(b)),
            Reply::TruncateOnce(b, n) => {
                self.replies
                    .lock()
                    .unwrap()
                    .insert(id.into(), Reply::Full(b.clone()));
                (b.len() - offset, b[offset..*n].to_vec())
            }
            Reply::Oversend(b) => {
                let mut more = send(b);
                more.push(0);
                (more.len(), more)
            }
            Reply::Stall(b) => {
                s.send.write_u16(200).await.unwrap();
                s.send.write_u64((b.len() - offset) as u64).await.unwrap();
                sleep(Duration::from_secs(30)).await;
                return;
            }
            Reply::Slow(b, chunk, pause) => {
                s.send.write_u16(200).await.unwrap();
                s.send.write_u64((b.len() - offset) as u64).await.unwrap();
                for part in b[offset..].chunks(*chunk) {
                    if s.send.write_all(part).await.is_err() {
                        return;
                    }
                    sleep(*pause).await;
                }
                let _ = s.send.shutdown().await;
                return;
            }
            Reply::Status(_) => unreachable!("answered above"),
            Reply::Gate(b, at, gate) => {
                s.send.write_u16(200).await.unwrap();
                s.send.write_u64((b.len() - offset) as u64).await.unwrap();
                let at = (*at).max(offset);
                let _ = s.send.write_all(&b[offset..at]).await;
                gate.notified().await;
                let _ = s.send.write_all(&b[at..]).await;
                let _ = s.send.shutdown().await;
                return;
            }
        };
        s.send.write_u16(200).await.unwrap();
        s.send.write_u64(declared as u64).await.unwrap();
        let _ = s.send.write_all(&body).await;
        let _ = s.send.shutdown().await;
    }
}
