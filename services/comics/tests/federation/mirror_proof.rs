//! Origin proofs through relays: forged, tampered, outside the group, and a
//! valid relay while the origin is offline. The relay is a real node whose
//! index, proofs and content the test configures.
use super::mirror::{empty, join};
use super::*;
use comics_server::mirror::{
    proof::{self, Proof, Proven},
    Entry, Kind,
};
use reader_node::{Incoming, NodeId};
use std::collections::HashMap;
use std::sync::Mutex;

struct Relay {
    node: Arc<Node>,
    index: Mutex<Vec<Entry>>,
    proofs: Mutex<HashMap<String, Proof>>,
    content: Mutex<HashMap<String, Vec<u8>>>,
    log: Mutex<Vec<String>>,
}

fn cbz(fill: u8, len: usize) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.resize(len, fill);
    bytes
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// The manifest an origin would offer for `bytes`.
fn manifest(origin: NodeId, id: &str, bytes: &[u8]) -> Entry {
    Entry {
        origin: origin.to_string(),
        id: id.into(),
        kind: Kind::Cbz,
        name: format!("Item {id}.cbz"),
        bytes: bytes.len() as u64,
        modified_secs: 1_700_000_000,
        modified_nanos: 0,
        generation: format!("v3-{:x}-1", bytes.len()),
        digest: Some(digest(bytes)),
    }
}

impl Relay {
    async fn join(dir: &Path, net: &InMemoryNetwork, host: &Server) -> Arc<Self> {
        let node = Arc::new(
            Node::open(dir.join("relay"), "Relay", Some(net.clone()))
                .await
                .unwrap(),
        );
        progress::pair(host, &node).await;
        let relay = Arc::new(Self {
            node,
            index: Mutex::default(),
            proofs: Mutex::default(),
            content: Mutex::default(),
            log: Mutex::default(),
        });
        let serving = relay.clone();
        tokio::spawn(async move {
            while let Ok(incoming) = serving.node.accept().await {
                let relay = serving.clone();
                tokio::spawn(async move { relay.answer(incoming).await });
            }
        });
        relay
    }

    fn offer(&self, entry: Entry, proof: Proof, bytes: Vec<u8>) {
        self.proofs.lock().unwrap().insert(entry.id.clone(), proof);
        self.content.lock().unwrap().insert(entry.id.clone(), bytes);
        self.index.lock().unwrap().push(entry);
    }

    fn fetched_content(&self) -> bool {
        self.log
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("/original/"))
    }

    async fn answer(&self, mut incoming: Incoming) {
        let s = &mut incoming.stream;
        let mut path = vec![0; s.recv.read_u32().await.unwrap() as usize];
        s.recv.read_exact(&mut path).await.unwrap();
        let path = String::from_utf8(path).unwrap();
        self.log.lock().unwrap().push(path.clone());
        let id = path
            .split('/')
            .nth(3)
            .and_then(|r| r.split('?').next())
            .unwrap_or("")
            .to_owned();
        let offset: usize = path.rsplit("offset=").next().unwrap().parse().unwrap_or(0);
        let body = if path == "mirror/v1/index" {
            let items = self.index.lock().unwrap().clone();
            Some(serde_json::to_vec(&json!({ "items": items })).unwrap())
        } else if path.contains("/digest/") {
            let proof = self.proofs.lock().unwrap().get(&id).cloned();
            proof.map(|p| serde_json::to_vec(&p).unwrap())
        } else {
            let bytes = self.content.lock().unwrap().get(&id).cloned();
            bytes.map(|b| b[offset..].to_vec())
        };
        match body {
            Some(body) => {
                s.send.write_u16(200).await.unwrap();
                s.send.write_u64(body.len() as u64).await.unwrap();
                let _ = s.send.write_all(&body).await;
            }
            None => {
                s.send.write_u16(404).await.unwrap();
                s.send.write_u64(0).await.unwrap();
            }
        }
        let _ = s.send.shutdown().await;
    }
}

/// A relay's change to an offered entry and the content it serves.
type Edit = fn(&mut Entry, &mut Vec<u8>, &[u8]);

/// B receives; A is a member origin that goes offline; R relays.
async fn group(dir: &Path, net: &InMemoryNetwork) -> (Server, Server, Arc<Relay>) {
    let b = empty(&dir.join("b"), net).await;
    let a = Server::start(&dir.join("a"), net).await;
    join(&b, &a).await;
    let relay = Relay::join(dir, net, &b).await;
    (a, b, relay)
}

#[tokio::test]
async fn a_relay_cannot_forge_a_proof_for_an_offline_origin() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b, relay) = group(dir.path(), &net).await;
        let a_id = a.node.id();
        a.stop().await;

        let bytes = cbz(1, 4_000);
        let claimed = manifest(a_id, "00000000000000f1", &bytes);
        // The relay signs A's manifest with its own key.
        let mut own = claimed.clone();
        own.origin = relay.node.id().to_string();
        let forged = Proof {
            digest: digest(&bytes),
            signature: proof::sign(&relay.node, &own, &digest(&bytes)).signature,
        };
        relay.offer(claimed, forged, bytes.clone());
        let garbage = manifest(a_id, "00000000000000f2", &bytes);
        relay.offer(
            garbage,
            Proof {
                digest: digest(&bytes),
                signature: "ab".repeat(64),
            },
            bytes,
        );

        let summary = b.sync(relay.node.id()).await;
        assert!(summary.copied.is_empty(), "{summary:?}");
        assert!(!relay.fetched_content(), "no content before a valid proof");
        assert!(b.store().held().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_relay_cannot_change_any_signed_field() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b, relay) = group(dir.path(), &net).await;
        let bytes = cbz(2, 4_000);
        let mut genuine = Vec::new();
        for n in 1..=4 {
            let entry = manifest(a.node.id(), &format!("00000000000000e{n}"), &bytes);
            let signed = proof::sign(&a.node, &entry, &digest(&bytes));
            genuine.push((entry, signed));
        }
        a.stop().await;

        let other = cbz(3, 5_000);
        let edits: [Edit; 4] = [
            |e, _, _| e.name = "Renamed.cbz".into(),
            |e, _, _| e.modified_secs += 60,
            |e, _, _| e.generation = "v3-fa-2".into(),
            // Other content, with its own size and digest in the entry.
            |e, content, other| {
                *content = other.to_vec();
                e.bytes = other.len() as u64;
                e.digest = Some(digest(other));
            },
        ];
        for ((mut entry, signed), edit) in genuine.into_iter().zip(edits) {
            let mut content = bytes.clone();
            edit(&mut entry, &mut content, &other);
            relay.offer(entry, signed, content);
        }

        let summary = b.sync(relay.node.id()).await;
        assert!(summary.copied.is_empty(), "{summary:?}");
        assert!(!relay.fetched_content(), "no content before a valid proof");
        assert!(b.store().held().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_self_signed_origin_outside_the_group_cannot_supply_through_a_relay() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (_a, b, relay) = group(dir.path(), &net).await;
        let stranger = Node::open(dir.path().join("stranger"), "Stranger", Some(net.clone()))
            .await
            .unwrap();
        let bytes = cbz(4, 4_000);
        let entry = manifest(stranger.id(), "00000000000000d1", &bytes);
        let signed = proof::sign(&stranger, &entry, &digest(&bytes));
        assert_eq!(proof::check(&entry, &signed), Ok(()), "a real signature");
        relay.offer(entry, signed, bytes);

        let summary = b.sync(relay.node.id()).await;
        assert!(summary.copied.is_empty(), "{summary:?}");
        assert!(
            !relay.fetched_content(),
            "no content from a stranger origin"
        );
        assert!(b.store().held().is_empty());
    })
    .await
    .unwrap();
}

async fn until_member(server: &Server, id: NodeId) {
    timeout(Duration::from_secs(5), async {
        while !server.node.members().await.iter().any(|m| m.id == id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("membership reaches the server");
}

#[tokio::test]
async fn a_valid_proof_travels_through_a_relay_while_the_origin_is_offline() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let r = empty(&dir.path().join("r"), &net).await;
        join(&a, &r).await;
        assert_eq!(r.sync(a.node.id()).await.copied.len(), 2);
        // Copies are offered once the library has activated them.
        r.refresh().await;
        let a_id = a.node.id();
        a.stop().await;

        let c = empty(&dir.path().join("c"), &net).await;
        join(&r, &c).await;
        until_member(&c, a_id).await;
        let relayed = c.sync(r.node.id()).await;
        assert_eq!(relayed.copied.len(), 2, "{relayed:?}");
        c.refresh().await;
        let store = c.store();
        let held = store.held();
        assert_eq!(held.len(), 2);
        for entry in &held {
            assert_eq!(entry.origin, a_id.to_string());
            let folder = store.content_path(entry).parent().unwrap().to_path_buf();
            let kept = proof::load(&folder).expect("the origin proof is kept");
            assert_eq!(proof::check(entry, &kept), Ok(()));
        }

        // A held copy whose stored manifest or proof changes is not trusted.
        let entry = &held[0];
        let item = store.root().join("items").join(&entry.id).join("item.json");
        let mut renamed = entry.clone();
        renamed.name = format!("Renamed.{}", entry.kind.extension());
        std::fs::write(&item, serde_json::to_vec(&renamed).unwrap()).unwrap();
        assert_eq!(store.held_version(&entry.id), None);
        std::fs::write(&item, serde_json::to_vec(entry).unwrap()).unwrap();
        assert!(store.held_version(&entry.id).is_some());
        let folder = store.content_path(entry).parent().unwrap().to_path_buf();
        let mut kept = proof::load(&folder).unwrap();
        let changed = if kept.signature.starts_with('0') {
            "1"
        } else {
            "0"
        };
        kept.signature.replace_range(..1, changed);
        proof::save(&folder, &kept).unwrap();
        assert_eq!(store.held_version(&entry.id), None);
    })
    .await
    .unwrap();
}

async fn until_not_member(server: &Server, id: NodeId) {
    timeout(Duration::from_secs(5), async {
        while server.node.members().await.iter().any(|m| m.id == id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the removal reaches the server");
}

#[tokio::test]
async fn a_removed_origin_cannot_supply_new_versions_through_a_relay() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        // B hosts the group; A is the origin; R holds verified copies of A's
        // originals, each with A's real proof.
        let b = empty(&dir.path().join("b"), &net).await;
        let a = Server::start(&dir.path().join("a"), &net).await;
        let r = empty(&dir.path().join("r"), &net).await;
        join(&b, &a).await;
        join(&b, &r).await;
        let a_id = a.node.id();
        until_member(&r, a_id).await;
        super::mirror::until_reachable(&r, &a).await;
        assert_eq!(r.sync(a.node.id()).await.copied.len(), 2);
        // Copies are offered once the library has activated them.
        r.refresh().await;
        a.stop().await;

        // While A is an offline member, R's proof for A holds on B.
        let held = r.store().held();
        let copier = b.copier(super::mirror::config());
        for entry in &held {
            let proven = copier.proof(r.node.id(), entry).await.unwrap();
            assert!(matches!(proven, Proven::Valid(_)), "{proven:?}");
        }

        b.node.remove(a_id).await.unwrap();
        assert_eq!(
            copier.proof(r.node.id(), &held[0]).await.unwrap(),
            Proven::Stranger
        );
        let summary = copier.sync_peer(r.node.id()).await.unwrap();
        assert!(summary.copied.is_empty(), "{summary:?}");
        assert_eq!(summary.refused.len(), 2, "{summary:?}");
        assert!(b.store().held().is_empty());

        // The relay learns of the removal and keeps the copies it holds.
        until_not_member(&r, a_id).await;
        assert_eq!(r.store().held(), held);
    })
    .await
    .unwrap();
}
