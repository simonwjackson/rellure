//! A replica whose switch to a new EPUB version is stuck still lists and
//! opens its titles for a fresh reader: identity decisions use the exact
//! version the catalog serves, not the older active pointer.
use super::mirror::{empty, join};
use super::progress::pair;
use super::*;
use support::epub_fixture::SyntheticEpub;

impl Server {
    async fn member_ask(&self, device: &Node, tag: &str, payload: Value) -> Value {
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
}

fn publication_id(server: &Server, name: &str) -> String {
    server
        .state
        .catalog
        .prose_publications(&server.state.cache_root)
        .unwrap()
        .into_iter()
        .find(|p| p.source_name == name)
        .unwrap()
        .id
}

#[tokio::test]
async fn a_fresh_reader_lists_and_opens_a_second_epub_while_the_first_switch_is_stuck() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let library = dir.path().join("a/library");
        sources(&library);
        SyntheticEpub::epub3("Second", "Writer", 2024).write_to(&library.join("Second.epub"));
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        assert_eq!(b.sync(a.node.id()).await.copied.len(), 3);
        b.refresh().await;
        let first = publication_id(&b, "Novel.epub");
        let second = publication_id(&b, "Second.epub");

        // A new version of the first EPUB reaches B; its catalog commit
        // lands, but every write of its item.json fails from now on.
        SyntheticEpub::epub3("Novel", "Other Author", 2026).write_to(&library.join("Novel.epub"));
        let copied = b.sync(a.node.id()).await;
        assert_eq!(copied.copied, vec![first.clone()], "{copied:?}");
        let blocker = b
            .state
            .cache_root
            .join("mirror/items")
            .join(&first)
            .join("item.json.tmp");
        std::fs::create_dir_all(blocker.join("held")).unwrap();
        b.refresh().await;
        let committed = b.store().committed(&first).expect("an unsettled switch");
        assert_eq!(
            b.state
                .catalog
                .prose_publication(&first)
                .unwrap()
                .unwrap()
                .source,
            b.store().content_path(&committed)
        );
        assert_ne!(b.store().held_version(&first), Some(committed));
        a.stop().await;

        // A fresh reader joins B and asks for the books.
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&b, &phone).await;
        let _ = b
            .copier(super::mirror::config())
            .sync_peer(phone.id())
            .await;
        let mut books = Value::Null;
        let ready = timeout(Duration::from_secs(10), async {
            loop {
                books = b.member_ask(&phone, "books.list", json!({})).await;
                if books["status"] == "ready" {
                    return;
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(ready.is_ok(), "books are listed: {books}");
        let listed: Vec<&str> = books["value"]["publications"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert!(listed.contains(&second.as_str()), "{books}");
        assert!(
            listed.contains(&first.as_str()),
            "the committed version is listed: {books}"
        );
        let publication = b.state.catalog.prose_publication(&second).unwrap().unwrap();
        let opened = b
            .member_ask(
                &phone,
                "publication.open",
                json!({"bookId":second,"generation":publication.generation}),
            )
            .await;
        assert_eq!(opened["status"], "ready", "{opened}");
    })
    .await
    .unwrap();
}
