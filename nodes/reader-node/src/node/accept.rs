//! A caller may drop `accept` at any await (a `select!` that completes
//! another branch does). A stream it already took off the queue must not be
//! lost with it: the next `accept` returns it.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

async fn pair(a: &Node, b: &Node) {
    a.introduce(b.identity().await).await.unwrap();
    b.ask(a.id()).await.unwrap();
    a.admit(&a.waiting().await[0]).await.unwrap();
    a.connect(b.id()).await.unwrap();
    while b.asking().await.is_some() {
        sleep(Duration::from_millis(5)).await;
    }
    b.connect(a.id()).await.unwrap();
}

impl Node {
    /// True while a stream waits on the incoming queue.
    async fn queued(&self) -> bool {
        !self.incoming.lock().await.streams.is_empty()
    }
}

#[tokio::test]
async fn a_dropped_accept_never_loses_the_stream_it_took() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let (x, y) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = Node::open(x.path(), "reader", Some(net.clone()))
            .await
            .unwrap();
        let b = Node::open(y.path(), "member", Some(net.clone()))
            .await
            .unwrap();
        pair(&a, &b).await;

        // A sync or a write holds the store when the stream comes.
        let held = a.store().data.lock().await;
        let mut s = b.stream(a.id(), Channel::Content).await.unwrap();
        s.send.write_u8(27).await.unwrap();
        while !a.queued().await {
            tokio::task::yield_now().await;
        }
        // accept takes the stream, then waits for the store; the caller
        // drops it there, as a select! that finished another branch does.
        {
            let first = a.accept();
            tokio::pin!(first);
            assert!(futures_poll_once(first.as_mut()).await.is_none());
        }
        assert!(!a.queued().await, "the dropped accept took the stream");
        drop(held);

        let mut incoming = timeout(Duration::from_secs(2), a.accept())
            .await
            .expect("the stream taken by the dropped accept is accepted")
            .unwrap();
        assert_eq!(incoming.peer, b.id());
        assert_eq!(incoming.stream.recv.read_u8().await.unwrap(), 27);
        incoming.stream.send.write_u8(42).await.unwrap();
        assert_eq!(s.recv.read_u8().await.unwrap(), 42);
    })
    .await
    .unwrap();
}

/// Poll `fut` until it cannot go on: Some(output) if it completed.
async fn futures_poll_once<F: std::future::Future>(
    mut fut: std::pin::Pin<&mut F>,
) -> Option<F::Output> {
    std::future::poll_fn(|cx| {
        std::task::Poll::Ready(match fut.as_mut().poll(cx) {
            std::task::Poll::Ready(v) => Some(v),
            std::task::Poll::Pending => None,
        })
    })
    .await
}

/// A stream parked by a dropped `accept` is checked again by the next one:
/// its peer was removed meanwhile, so it is closed unanswered, and the next
/// stream, from a member that remains, is returned.
#[tokio::test]
async fn a_parked_stream_from_a_removed_peer_is_dropped_on_recheck() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let dirs = [
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        ];
        let open = |i: usize, name| Node::open(dirs[i].path(), name, Some(net.clone()));
        let a = open(0, "reader").await.unwrap();
        let b = open(1, "removed").await.unwrap();
        let c = open(2, "remaining").await.unwrap();
        pair(&a, &b).await;
        pair(&a, &c).await;

        // b's stream is taken by an accept that is dropped while the store
        // is held.
        let held = a.store().data.lock().await;
        let mut from_b = b.stream(a.id(), Channel::Content).await.unwrap();
        from_b.send.write_u8(1).await.unwrap();
        while !a.queued().await {
            tokio::task::yield_now().await;
        }
        {
            let first = a.accept();
            tokio::pin!(first);
            assert!(futures_poll_once(first.as_mut()).await.is_none());
        }
        assert!(!a.queued().await, "the dropped accept parked b's stream");
        drop(held);

        // b is removed; c, which remains, asks next.
        a.remove(b.id()).await.unwrap();
        let mut from_c = c.stream(a.id(), Channel::Content).await.unwrap();
        from_c.send.write_u8(2).await.unwrap();
        let mut incoming = a.accept().await.unwrap();
        assert_eq!(incoming.peer, c.id(), "only the remaining member is served");
        assert_eq!(incoming.stream.recv.read_u8().await.unwrap(), 2);
        incoming.stream.send.write_u8(42).await.unwrap();
        assert_eq!(from_c.recv.read_u8().await.unwrap(), 42);
        // b's parked stream was closed unanswered.
        assert!(from_b.recv.read_u8().await.is_err());
    })
    .await
    .unwrap();
}
