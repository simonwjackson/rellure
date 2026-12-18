//! A chapter is accepted only from a holder that names the version this
//! device lists, on the chapter answer itself. A holder with the same
//! generation and other bytes (a same-size same-mtime replacement) opens
//! the publication like the right one; its chapter must never be shown or
//! stored under this version.
use super::*;
use comics_rpc::*;
use reader_node::Channel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const POISON: &str = "Text of another revision.";

/// A real member that opens publications as the server does and answers
/// every chapter with another revision's text, naming no version.
struct OtherRevision {
    _dir: TempDir,
    node: Arc<Node>,
    task: JoinHandle<()>,
}
impl Drop for OtherRevision {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl OtherRevision {
    /// Joins with an identity that sorts before the server's, so readers
    /// ask it first.
    async fn join(s: &Server) -> Self {
        let (dir, node) = loop {
            let dir = TempDir::new().unwrap();
            let node = Node::open(dir.path().join("node"), "Other", Some(s.net.clone()))
                .await
                .unwrap();
            if node.id() < s.node.id() {
                break (dir, Arc::new(node));
            }
        };
        s.node.introduce(node.identity().await).await.unwrap();
        node.ask(s.node.id()).await.unwrap();
        s.node
            .admit(&s.node.waiting().await.remove(0))
            .await
            .unwrap();
        timeout(Duration::from_secs(6), async {
            while node.join_state().await != reader_node::JoinState::Joined {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let task = serve_other(node.clone(), s.state.clone());
        let identity = s.state.positions.identity().unwrap();
        timeout(Duration::from_secs(6), async {
            while !identity.trusted(&node.id()) {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the server classifies the holder");
        Self {
            _dir: dir,
            node,
            task,
        }
    }
}
fn serve_other(node: Arc<Node>, state: Arc<AppState>) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok(request) = node.accept().await {
            let state = state.clone();
            tokio::spawn(async move {
                let mut stream = request.stream;
                let Ok(n) = stream.recv.read_u32().await else {
                    return;
                };
                let mut body = vec![0; n as usize];
                if stream.recv.read_exact(&mut body).await.is_err() {
                    return;
                }
                match request.channel {
                    Channel::Rpc => {
                        // Parse loosely, as an older member would: it reads
                        // the fields it knows and ignores the rest.
                        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        let response = match value["_tag"].as_str() {
                            Some("publication.open") => comics_server::rpc::dispatch::dispatch(
                                &state,
                                serde_json::from_slice(&body).unwrap(),
                            ),
                            Some("book.chapter") => {
                                RpcResponse::BookChapter(ChapterOutcome::Ready(vec![RpcBlock {
                                    text: POISON.into(),
                                    kind: RpcBlockKind::Paragraph,
                                    blank_lines_before: 0,
                                    blank_lines_after: 0,
                                }]))
                            }
                            _ => return,
                        };
                        let data = serde_json::to_vec(&response).unwrap();
                        let _ = stream.send.write_u32(data.len() as u32).await;
                        let _ = stream.send.write_all(&data).await;
                        let _ = stream.send.shutdown().await;
                    }
                    Channel::Content => {
                        let url = String::from_utf8(body).unwrap();
                        if url == comics_rpc::MIRROR_ROLE_PATH {
                            let _ = stream.send.write_u16(200).await;
                            let role = comics_rpc::READER_ROLE;
                            let _ = stream.send.write_u64(role.len() as u64).await;
                            let _ = stream.send.write_all(role).await;
                        } else {
                            let _ = stream.send.write_u16(404).await;
                            let _ = stream.send.write_u64(0).await;
                        }
                        let _ = stream.send.shutdown().await;
                    }
                    Channel::Records | Channel::Upload => {}
                }
            });
        }
    })
}
fn book_id(catalog: &Catalog) -> String {
    catalog
        .items
        .iter()
        .find(|item| matches!(item.kind, Kind::Book { .. }))
        .unwrap()
        .id
        .clone()
}
fn poisoned(blocks: &[Block]) -> bool {
    blocks.iter().any(|b| b.text.contains(POISON))
}

#[tokio::test]
async fn a_same_generation_holder_never_supplies_a_chapter_for_this_version() {
    let s = Server::new().await;
    support::add_book(&s.state);
    let dir = TempDir::new().unwrap();
    let (tablet, _) = s.pair(&dir, "Tablet").await;
    let other = OtherRevision::join(&s).await;
    link(&tablet, other.node.id(), true).await;
    let id = book_id(&ready(tablet.catalog()).await);
    let key = ready(tablet.contents(&id, &seen(tablet.catalog(), &id).await))
        .await
        .remove(0)
        .key;

    // The other holder is asked first and answers at once; its chapter
    // names no version, so the server's chapter wins.
    let blocks = ready(tablet.chapter(&id, &seen(tablet.catalog(), &id).await, &key))
        .await
        .blocks;
    assert!(!blocks.is_empty());
    assert!(!poisoned(&blocks), "{blocks:?}");
}

#[tokio::test]
async fn failover_trusts_only_a_holder_that_names_the_version() {
    let s = Server::new().await;
    support::add_book(&s.state);
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (phone, p) = s.pair(&a, "Phone").await;
    let (tablet, t) = s.pair(&b, "Tablet").await;
    let id = book_id(
        &answer(phone.catalog())
            .await
            .expect("step 1: phone.catalog()"),
    );
    answer(tablet.catalog())
        .await
        .expect("step 2: tablet.catalog()");
    let key = answer(tablet.contents(&id, &seen(tablet.catalog(), &id).await))
        .await
        .expect("step 3: tablet.contents(&id, &seen(tablet.catalog(), &id).await)")
        .remove(0)
        .key;
    let online = answer(phone.chapter(&id, &seen(phone.catalog(), &id).await, &key))
        .await
        .expect("step 4: phone.chapter(&id, &seen(phone.catalog(), &id).await, &key)");
    assert!(answer(phone.keep(&id, true))
        .await
        .expect("step 5: phone.keep(&id, true)"));
    let other = OtherRevision::join(&s).await;
    link(&tablet, other.node.id(), true).await;
    link(&tablet, p, true).await;
    s.cut(&tablet, t).await;

    // The kept reader names the version on its chapter answer.
    let blocks = answer(tablet.chapter(&id, &seen(tablet.catalog(), &id).await, &key))
        .await
        .expect("step 6: tablet.chapter(&id, &seen(tablet.catalog(), &id).await, &key)");
    assert_eq!(blocks, online);

    // With only the unversioned holder left, nothing is shown or stored.
    let c = TempDir::new().unwrap();
    let (late, l) = s.pair(&c, "Late").await;
    answer(late.catalog())
        .await
        .expect("step 7: late.catalog()");
    answer(late.contents(&id, &seen(late.catalog(), &id).await))
        .await
        .expect("step 8: late.contents(&id, &seen(late.catalog(), &id).await)");
    link(&late, other.node.id(), true).await;
    s.cut(&late, l).await;
    s.net.cut(l, p);
    link(&late, p, false).await;
    let first = answer(late.chapter(&id, &seen(late.catalog(), &id).await, &key)).await;
    assert!(
        !first.as_ref().is_ok_and(|text| poisoned(&text.blocks)),
        "{first:?}"
    );
    assert!(first.is_err(), "{first:?}");
    // A second read does not find a stored poisoned chapter either.
    let again = answer(late.chapter(&id, &seen(late.catalog(), &id).await, &key)).await;
    assert!(again.is_err(), "{again:?}");
}
