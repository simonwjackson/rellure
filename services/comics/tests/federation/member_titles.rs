//! A native reader's member requests reach only titles that discovery has
//! checked. Held titles withhold catalog lists without emptying them;
//! quarantined titles are not found; other titles stay readable.
use super::identity::{comic, place, root, shared_id, SHARED};
use super::identity_evidence::{evidence, library};
use super::mirror::config;
use super::mirror_member::{cbz, digest, Member, Reply};
use super::progress::pair;
use super::*;
use comics_rpc::identity_conflict_item;
use comics_server::identity::state::Access;
use reader_node::NodeId;

fn checks() -> comics_server::mirror::fetch::Config {
    comics_server::mirror::fetch::Config {
        copy: false,
        ..config()
    }
}

impl Server {
    /// The whole reply, whatever its status.
    async fn ask(&self, device: &Node, tag: &str, payload: Value) -> Value {
        let request = json!({"_tag":tag,"payload":payload});
        let mut stream = self
            .stream(device, Channel::Rpc, request.to_string().as_bytes())
            .await;
        let mut bytes = vec![0; stream.recv.read_u32().await.unwrap() as usize];
        stream.recv.read_exact(&mut bytes).await.unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["_tag"], tag);
        reply["outcome"].clone()
    }

    /// The catalog once the server's own passes have checked every member.
    pub(super) async fn checked_catalog(&self, device: &Node) -> Value {
        let mut last = Value::Null;
        let ready = timeout(Duration::from_secs(10), async {
            loop {
                last = self.ask(device, "library.snapshot", json!({})).await;
                if last["status"] == "ready" {
                    return last["value"].clone();
                }
                pending(&last);
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        ready.unwrap_or_else(|_| panic!("members are checked: {last}"))
    }

    /// Run one check pass against `peer`; a reader is classified by it.
    async fn check(&self, peer: NodeId) {
        let _ = self.copier(checks()).sync_peer(peer).await;
    }

    fn first_page(&self, id: &str) -> String {
        let manifest = self.state.catalog.manifest(id).unwrap().unwrap();
        manifest.pages[0].src.clone()
    }
}

/// `access_all` agrees with single-ID `access` for every catalog title,
/// originals, publications and failures alike. An ID without a local title
/// is absent from the batch. Returns each single-ID decision.
///
/// The decisions are compared only when no identity change landed while
/// they were taken: a mark that arrives between the batch and a single
/// decision is a newer state, not a disagreement. The bridge may be
/// applying evidence while a test polls this.
async fn parity(s: &Server) -> Vec<(String, Access)> {
    let registry = s.state.positions.identity().unwrap();
    let members: Vec<NodeId> = s.node.members().await.into_iter().map(|m| m.id).collect();
    let catalog = s.state.catalog.clone();
    let cache = s.state.cache_root.clone();
    tokio::task::spawn_blocking(move || {
        let mut changes = registry.changes();
        loop {
            changes.borrow_and_update();
            let all = registry.access_all(&members).unwrap();
            let ids = catalog
                .books()
                .unwrap()
                .into_iter()
                .map(|b| b.id)
                .chain(
                    catalog
                        .prose_publications(&cache)
                        .unwrap()
                        .into_iter()
                        .map(|p| p.id),
                )
                .chain(catalog.prose_failures().unwrap().into_iter().map(|f| f.id));
            let decided: Vec<(String, Access, bool)> = ids
                .map(|id| {
                    let single = registry.access(&id, &members).unwrap();
                    let conflicted = registry.is_conflicted(&id);
                    (id, single, conflicted)
                })
                .collect();
            if changes.has_changed().unwrap() {
                continue;
            }
            return decided
                .into_iter()
                .map(|(id, single, conflicted)| {
                    match all.get(&id) {
                        Some((_, batch)) => assert_eq!(batch, &single, "{id}"),
                        // No local title: only a marked ID is decided, quarantined.
                        None if conflicted => assert_eq!(single, Access::Quarantined, "{id}"),
                        None => assert_eq!(single, Access::Open, "{id}"),
                    }
                    (id, single)
                })
                .collect();
        }
    })
    .await
    .unwrap()
}

fn broken_epub(library: &Path) {
    std::fs::create_dir_all(library).unwrap();
    std::fs::write(library.join("Broken.epub"), b"not an archive").unwrap();
}

fn pending(outcome: &Value) {
    assert_eq!(outcome["status"], "unavailable", "{outcome}");
    assert_eq!(outcome["value"]["code"], "identity-pending", "{outcome}");
    assert_eq!(outcome["value"]["retryable"], true, "{outcome}");
}

/// The IDs in a ready `position.list` reply.
fn placed(outcome: &Value) -> Vec<String> {
    assert_eq!(outcome["status"], "ready", "{outcome}");
    let mut ids: Vec<String> = outcome["value"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    ids.sort();
    ids
}

fn listed(outcome: &Value) -> Vec<String> {
    assert_eq!(outcome["status"], "ready", "{outcome}");
    let mut ids: Vec<String> = outcome["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["book"]["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn an_unverified_member_holds_every_title_from_a_native_reader() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        sources(&dir.path().join("s/library"));
        broken_epub(&dir.path().join("s/library"));
        let s = Server::start_passive(&dir.path().join("s"), &net).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        s.check(phone.id()).await;
        s.check(old.id()).await;
        let comic = s.state.catalog.books().unwrap()[0].id.clone();
        let page = s.first_page(&comic);
        place(&s, &comic, 2).await;
        let publication = s
            .state
            .catalog
            .prose_publications(&s.state.cache_root)
            .unwrap()
            .remove(0);
        let book_place = json!({"bookId":publication.id,"generation":publication.generation});

        // The old server proves nothing: nothing reaches the reader, and no
        // list is a complete, empty one.
        pending(&s.ask(&phone, "library.snapshot", json!({})).await);
        pending(&s.ask(&phone, "books.list", json!({})).await);
        pending(&s.ask(&phone, "book.open", json!({"bookId":comic})).await);
        s.content(&phone, &page, 503).await;
        // Places are held like the titles; the web reader still reads them.
        pending(
            &s.ask(&phone, "position.read", json!({"bookId":comic}))
                .await,
        );
        pending(
            &s.ask(&phone, "book.position.read", book_place.clone())
                .await,
        );
        assert!(placed(&s.ask(&phone, "position.list", json!({})).await).is_empty());
        let web = s.web("position.read", json!({"bookId":comic})).await;
        assert_eq!(web["outcome"]["value"]["page"], 2, "{web}");
        let decisions = parity(&s).await;
        assert_eq!(decisions.len(), 3, "a comic, a publication and a failure");
        assert!(decisions.iter().all(|(_, a)| matches!(a, Access::Held(_))));
        // The web reader on this server is not a member request.
        let web = s.web("library.snapshot", json!({})).await;
        assert_eq!(web["outcome"]["status"], "ready", "{web}");

        // Without it every title is checked and readable.
        s.node.remove(old.id()).await.unwrap();
        assert!(parity(&s).await.iter().all(|(_, a)| *a == Access::Open));
        assert_eq!(
            listed(&s.ask(&phone, "library.snapshot", json!({})).await),
            vec![comic.clone()]
        );
        let books = s.ask(&phone, "books.list", json!({})).await;
        assert_eq!(books["status"], "ready", "{books}");
        let publication = books["value"]["publications"][0].clone();
        let opened = s.ask(&phone, "book.open", json!({"bookId":comic})).await;
        assert_eq!(opened["status"], "ready", "{opened}");
        assert!(!s.content(&phone, &page, 200).await.is_empty());
        let read = s
            .ask(&phone, "position.read", json!({"bookId":comic}))
            .await;
        assert_eq!(read["status"], "found", "{read}");
        assert_eq!(read["value"]["page"], 2, "{read}");
        assert_eq!(
            placed(&s.ask(&phone, "position.list", json!({})).await),
            vec![comic.clone()]
        );
        let read = s.ask(&phone, "book.position.read", book_place).await;
        assert_ne!(read["status"], "unavailable", "{read}");
        let request = json!({"bookId":publication["id"],"generation":publication["generation"]});
        let opened = s.ask(&phone, "publication.open", request).await;
        assert_eq!(opened["status"], "ready", "{opened}");
        assert!(!s
            .content(&phone, publication["cover"].as_str().unwrap(), 200)
            .await
            .is_empty());

        // Another library's verified evidence quarantines the comic: hidden,
        // not pending. A bare mark without evidence would be lifted again.
        let other = library(dir.path(), "library", &net, &s).await;
        let marker = identity_conflict_item(&comic);
        let proof = evidence(&comic, &s.node, &other.node, &other.node);
        s.node.write_from(&marker, proof, &[]).await.unwrap();
        let quarantined = timeout(Duration::from_secs(10), async {
            while !parity(&s)
                .await
                .contains(&(comic.clone(), Access::Quarantined))
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            quarantined.is_ok(),
            "verified evidence quarantines the comic"
        );
        assert!(listed(&s.ask(&phone, "library.snapshot", json!({})).await).is_empty());
        let opened = s.ask(&phone, "book.open", json!({"bookId":comic})).await;
        assert_eq!(opened["status"], "notFound", "{opened}");
        s.content(&phone, &page, 404).await;
        // Still marked once its file is gone and before a rescan.
        std::fs::remove_file(dir.path().join("s/library/Issue.cbz")).unwrap();
        assert!(parity(&s)
            .await
            .contains(&(comic.clone(), Access::Quarantined)));
        assert!(listed(&s.ask(&phone, "library.snapshot", json!({})).await).is_empty());
        let books = s.ask(&phone, "books.list", json!({})).await;
        assert_eq!(
            books["status"], "ready",
            "unrelated titles stay listed: {books}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_quarantined_title_is_not_found_and_other_titles_stay_readable() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 2, 10);
        comic(&s_root.join("library/Other/Issue 002.cbz"), 2, 50);
        broken_epub(&s_root.join("library"));
        let s = Server::start_passive(&s_root, &net).await;
        let books = s.state.catalog.books().unwrap();
        let shared = books
            .iter()
            .find(|b| b.source.ends_with(SHARED))
            .unwrap()
            .id
            .clone();
        let other = books.iter().find(|b| b.id != shared).unwrap().id.clone();
        place(&s, &shared, 2).await;
        place(&s, &other, 3).await;
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        s.check(phone.id()).await;
        let member = Member::open(dir.path(), "member", &net).await;
        let bytes = cbz(9, 777);
        member.offer(
            &shared,
            "Issue 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        member.pair(&s).await;
        s.check(member.node.id()).await;
        assert!(s.cli(&["conflicts"]).await.contains(&shared));
        let decisions = parity(&s).await;
        assert!(decisions.contains(&(shared.clone(), Access::Quarantined)));
        assert!(decisions.contains(&(other.clone(), Access::Open)));
        let books = s.ask(&phone, "books.list", json!({})).await;
        assert_eq!(books["status"], "ready", "{books}");
        assert_eq!(
            books["value"]["failures"].as_array().unwrap().len(),
            1,
            "{books}"
        );

        assert_eq!(
            listed(&s.ask(&phone, "library.snapshot", json!({})).await),
            vec![other.clone()]
        );
        let opened = s.ask(&phone, "book.open", json!({"bookId":shared})).await;
        assert_eq!(opened["status"], "notFound", "{opened}");
        s.content(&phone, &s.first_page(&shared), 404).await;
        let opened = s.ask(&phone, "book.open", json!({"bookId":other})).await;
        assert_eq!(opened["status"], "ready", "{opened}");
        assert!(!s
            .content(&phone, &s.first_page(&other), 200)
            .await
            .is_empty());

        // The quarantined place is not disclosed; the other one is.
        let read = s
            .ask(&phone, "position.read", json!({"bookId":shared}))
            .await;
        assert_eq!(read["status"], "missing", "{read}");
        let read = s
            .ask(&phone, "position.read", json!({"bookId":other}))
            .await;
        assert_eq!(read["value"]["page"], 3, "{read}");
        assert_eq!(
            placed(&s.ask(&phone, "position.list", json!({})).await),
            vec![other.clone()]
        );
        let web = s.web("position.list", json!({})).await;
        assert_eq!(
            web["outcome"]["value"].as_object().unwrap().len(),
            2,
            "{web}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_title_added_later_under_the_same_id_and_size_is_held_again() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 2, 10);
        let s = Server::start_passive(&s_root, &net).await;
        let id = shared_id(&s);
        let page = s.first_page(&id);
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        s.check(phone.id()).await;
        assert_eq!(
            listed(&s.ask(&phone, "library.snapshot", json!({})).await),
            vec![id.clone()]
        );
        s.content(&phone, &page, 200).await;

        // A library joins with the same ID, name and size. Its digest names
        // another origin and cannot be proven here, so the title is held.
        let len = std::fs::metadata(s_root.join("library").join(SHARED))
            .unwrap()
            .len() as usize;
        let member = Member::open(dir.path(), "member", &net).await;
        let bytes = cbz(3, len);
        let stranger = reader(&dir.path().join("stranger"), "Stranger", &net)
            .await
            .id()
            .to_string();
        member.claim(
            &stranger,
            &id,
            "Issue 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        member.pair(&s).await;
        for state in ["unverified", "checked"] {
            pending(&s.ask(&phone, "library.snapshot", json!({})).await);
            pending(&s.ask(&phone, "book.open", json!({"bookId":id})).await);
            s.content(&phone, &page, 503).await;
            if state == "unverified" {
                s.check(member.node.id()).await;
                assert!(!s.cli(&["conflicts"]).await.contains("conflict\t"));
            }
        }
    })
    .await
    .unwrap();
}
