//! Several holders with the server cut: a real kept reader and a configured
//! member node that answers slowly, partly, wrongly or not at all.
use super::*;
use comics_rpc::*;
use reader_node::Channel;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Notify,
};

/// How the configured holder answers a content request.
#[derive(Clone, Copy, Debug)]
enum Content {
    /// Header, then one byte every 20 ms until the reader lets go.
    Stall,
    /// Header for 4096 bytes, 128 bytes, then end of stream.
    Truncate,
    Missing,
    Close,
    /// Claims more than any reply may hold.
    Oversize,
}
/// How the configured holder answers catalog requests.
#[derive(Clone, Copy, Debug)]
enum Catalog {
    Silent,
    /// Another comic list, then no books list or status.
    ListThenStall,
    /// Another comic list, then the stream closes.
    ListThenClose,
    /// The server's lists, then no status.
    StatusStalls,
}
struct Config {
    content: Mutex<Content>,
    catalog: Mutex<Catalog>,
    asked: AtomicUsize,
    lists: AtomicUsize,
    started: Notify,
    released: Notify,
}
/// A real member node with configured replies. Its manifests name another
/// version of each comic, and it serves other bytes for that version's pages,
/// so a mixed read shows in the page bytes.
struct InMemoryHolder {
    _dir: TempDir,
    node: Arc<Node>,
    config: Arc<Config>,
    task: JoinHandle<()>,
}
impl Drop for InMemoryHolder {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl InMemoryHolder {
    /// Joins through the server with an identity that sorts before `before`,
    /// so readers ask this holder first.
    async fn join(s: &Server, before: NodeId) -> Self {
        let (dir, node) = loop {
            let dir = TempDir::new().unwrap();
            let node = Node::open(dir.path().join("node"), "Holder", Some(s.net.clone()))
                .await
                .unwrap();
            if node.id() < before {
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
        let config = Arc::new(Config {
            content: Mutex::new(Content::Close),
            catalog: Mutex::new(Catalog::Silent),
            asked: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            started: Notify::new(),
            released: Notify::new(),
        });
        let task = Self::serve(node.clone(), s.state.clone(), config.clone());
        // The server's pass classifies the holder; until then it holds
        // every title back from members.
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
            config,
            task,
        }
    }
    fn set(&self, content: Content) {
        *self.config.content.lock().unwrap() = content;
    }
    fn set_catalog(&self, catalog: Catalog) {
        *self.config.catalog.lock().unwrap() = catalog;
    }
    fn lists(&self) -> usize {
        self.config.lists.load(Ordering::SeqCst)
    }
    fn asked(&self) -> usize {
        self.config.asked.load(Ordering::SeqCst)
    }
    fn serve(node: Arc<Node>, state: Arc<AppState>, config: Arc<Config>) -> JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok(request) = node.accept().await {
                let (state, config) = (state.clone(), config.clone());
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
                        Channel::Rpc => rpc(&mut stream, &state, &config, &body).await,
                        Channel::Content => {
                            let url = String::from_utf8(body).unwrap();
                            content(&mut stream, &config, &url).await
                        }
                        Channel::Records | Channel::Upload => {}
                    }
                });
            }
        })
    }
}
async fn rpc(stream: &mut reader_node::Stream, state: &AppState, config: &Config, body: &[u8]) {
    let request: RpcRequest = serde_json::from_slice(body).unwrap();
    let real =
        || comics_server::rpc::dispatch::dispatch(state, serde_json::from_slice(body).unwrap());
    let catalog = *config.catalog.lock().unwrap();
    let mut response = match (&request, catalog) {
        (RpcRequest::BookOpen(_), _) => real(),
        (RpcRequest::LibrarySnapshot(_), Catalog::Silent) => return,
        (RpcRequest::LibrarySnapshot(_), _) => {
            config.lists.fetch_add(1, Ordering::SeqCst);
            real()
        }
        (RpcRequest::BooksList(_), Catalog::StatusStalls) => real(),
        (RpcRequest::BooksList(_) | RpcRequest::SystemStatus(_), Catalog::ListThenStall)
        | (RpcRequest::SystemStatus(_), Catalog::StatusStalls) => {
            return std::future::pending().await
        }
        _ => return,
    };
    match (&mut response, catalog) {
        (RpcResponse::BookOpen(BookOpenOutcome::Ready(open)), _) => {
            open.book.cover = Some("/covers/stale.jpg".into());
            for page in &mut open.pages {
                page.src.push_str("&stale");
            }
        }
        (
            RpcResponse::LibrarySnapshot(LibrarySnapshotOutcome::Ready(comics)),
            Catalog::ListThenStall | Catalog::ListThenClose,
        ) => comics[0].book.id = "mixed".into(),
        _ => {}
    }
    let data = serde_json::to_vec(&response).unwrap();
    let _ = stream.send.write_u32(data.len() as u32).await;
    let _ = stream.send.write_all(&data).await;
    let _ = stream.send.shutdown().await;
}
async fn content(stream: &mut reader_node::Stream, config: &Config, url: &str) {
    let send = &mut stream.send;
    // A holder is a reader: it says so, as the reader library does.
    if url == comics_rpc::MIRROR_ROLE_PATH {
        let _ = send.write_u16(200).await;
        let _ = send.write_u64(comics_rpc::READER_ROLE.len() as u64).await;
        let _ = send.write_all(comics_rpc::READER_ROLE).await;
        let _ = send.shutdown().await;
        return;
    }
    if url.contains("stale") {
        let _ = send.write_u16(200).await;
        let _ = send.write_u64(4096).await;
        let _ = send.write_all(&[9; 4096]).await;
        let _ = send.shutdown().await;
        return;
    }
    config.asked.fetch_add(1, Ordering::SeqCst);
    let behavior = *config.content.lock().unwrap();
    match behavior {
        Content::Stall => {
            let _ = send.write_u16(200).await;
            let _ = send.write_u64(4096).await;
            config.started.notify_one();
            while send.write_all(&[0]).await.is_ok() && send.flush().await.is_ok() {
                sleep(Duration::from_millis(20)).await;
            }
            config.released.notify_one();
        }
        Content::Truncate => {
            let _ = send.write_u16(200).await;
            let _ = send.write_u64(4096).await;
            let _ = send.write_all(&[0; 128]).await;
            let _ = send.shutdown().await;
        }
        Content::Missing => {
            let _ = send.write_u16(404).await;
            let _ = send.write_u64(0).await;
            let _ = send.shutdown().await;
        }
        Content::Close => {}
        Content::Oversize => {
            let _ = send.write_u16(200).await;
            let _ = send.write_u64(u64::MAX).await;
            let _ = send.flush().await;
        }
    }
}
/// The server's page files are 4096 copies of the page number.
fn whole(page: &[u8], number: u8) -> bool {
    page.len() == 4096 && page.iter().all(|&b| b == number)
}
/// The server is cut from both readers; the phone keeps "a"; the holder
/// sorts first among the tablet's reachable members.
async fn readers_without_server(
    s: &Server,
    a: &TempDir,
    b: &TempDir,
) -> (LiveLibrary, NodeId, LiveLibrary, NodeId, InMemoryHolder) {
    let (phone, p) = s.pair(a, "Phone").await;
    let (tablet, t) = s.pair(b, "Tablet").await;
    ready(phone.catalog()).await;
    ready(tablet.catalog()).await;
    assert!(ready(phone.keep("a", true)).await);
    let holder = InMemoryHolder::join(s, p).await;
    link(&tablet, holder.node.id(), true).await;
    link(&tablet, p, true).await;
    s.cut(&tablet, t).await;
    s.cut(&phone, p).await;
    (phone, p, tablet, t, holder)
}
#[tokio::test]
async fn slow_failing_and_stale_holders_yield_to_a_kept_reader() {
    let s = Server::new().await;
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (_phone, p, tablet, _, holder) = readers_without_server(&s, &a, &b).await;
    for behavior in [
        Content::Stall,
        Content::Truncate,
        Content::Missing,
        Content::Close,
        Content::Oversize,
    ] {
        holder.set(behavior);
        assert!(!ready(tablet.keep("a", false)).await);
        let asked = holder.asked();
        let start = Instant::now();
        let page = ready(tablet.page("a", &seen(tablet.catalog(), "a").await, 2)).await;
        let took = start.elapsed();
        assert!(whole(&page, 2), "{behavior:?}: {:?}", &page[..4]);
        // The wire deadline is 20 s; a sequential read would wait for it.
        assert!(took < Duration::from_secs(3), "{behavior:?} took {took:?}");
        assert_eq!(
            holder.asked(),
            asked + 1,
            "{behavior:?}: first holder asked"
        );
    }
    // The abandoned stalled stream was reset, not left open.
    timeout(Duration::from_secs(5), holder.config.released.notified())
        .await
        .unwrap();
    let place = ready(tablet.content_place("a")).await;
    let ids: Vec<_> = place.holders.iter().map(|m| m.id.clone()).collect();
    // A holder of another version does not hold this one.
    assert_eq!(ids, [p.to_string()]);
}
#[tokio::test]
async fn a_link_dropped_mid_reply_moves_to_the_next_holder() {
    let s = Server::new().await;
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (_phone, p, tablet, t, holder) = readers_without_server(&s, &a, &b).await;
    holder.set(Content::Stall);
    let reply = tablet.page("a", &seen(tablet.catalog(), "a").await, 3);
    timeout(Duration::from_secs(4), holder.config.started.notified())
        .await
        .unwrap();
    s.net.cut(holder.node.id(), t);
    assert!(whole(&ready(reply).await, 3));
    // What the tablet stored is whole: it opens with every link cut.
    s.net.cut(p, t);
    link(&tablet, p, false).await;
    assert!(whole(
        &ready(tablet.page("a", &seen(tablet.catalog(), "a").await, 3)).await,
        3
    ));
}
#[tokio::test]
async fn a_partial_catalog_never_blocks_or_mixes_with_a_complete_one() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (reader, id) = s.pair(&d, "Phone").await;
    let holder = InMemoryHolder::join(&s, s.node.id()).await;
    link(&reader, holder.node.id(), true).await;
    for behavior in [
        Catalog::ListThenStall,
        Catalog::ListThenClose,
        Catalog::StatusStalls,
    ] {
        if let Catalog::StatusStalls = behavior {
            // Only the holder whose status never comes is left.
            s.cut(&reader, id).await;
        }
        holder.set_catalog(behavior);
        let lists = holder.lists();
        let start = Instant::now();
        let catalog = ready(reader.catalog()).await;
        let took = start.elapsed();
        let mut ids: Vec<_> = catalog.items.iter().map(|i| i.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["a", "b"], "{behavior:?}");
        assert_eq!(catalog.locations, s.state.library_locations, "{behavior:?}");
        // The wire deadline is 20 s per request.
        assert!(took < Duration::from_secs(3), "{behavior:?} took {took:?}");
        assert_eq!(
            holder.lists(),
            lists + 1,
            "{behavior:?}: first holder asked"
        );
    }
}
