use reader_node::*;
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout, Duration},
};

async fn pair(a: &Node, b: &Node) {
    a.introduce(b.identity().await).await.unwrap();
    let code = b.ask(a.id()).await.unwrap();
    assert_eq!(code, a.waiting().await[0].code);
    assert!(a.connect(b.id()).await.is_err());
    a.admit(&a.waiting().await[0]).await.unwrap();
    a.connect(b.id()).await.unwrap();
    while b.asking().await.is_some() {
        sleep(Duration::from_millis(5)).await;
    }
    b.connect(a.id()).await.unwrap();
}
async fn exchange(a: &Node, b: &Node) {
    let mut s = b.stream(a.id(), Channel::Content).await.unwrap();
    s.send.write_u8(27).await.unwrap();
    let mut incoming = a.accept().await.unwrap();
    assert_eq!(incoming.peer, b.id());
    assert_eq!(incoming.channel, Channel::Content);
    assert_eq!(incoming.stream.recv.read_u8().await.unwrap(), 27);
    incoming.stream.send.write_u8(42).await.unwrap();
    assert_eq!(s.recv.read_u8().await.unwrap(), 42);
}
#[tokio::test]
#[ignore = "needs public iroh infrastructure"]
async fn real_iroh() {
    timeout(Duration::from_secs(100), async {
        let (x, y) = (tempdir().unwrap(), tempdir().unwrap());
        let a = Node::open(x.path(), "server", None).await.unwrap();
        let b = Node::open(y.path(), "device", None).await.unwrap();
        pair(&a, &b).await;
        exchange(&a, &b).await;
        let r = a.write("issue", vec![27]).await.unwrap();
        while b.read(&Key::Progress("issue".into())).await != std::slice::from_ref(&r) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn restart_partition_and_revocation() {
    timeout(Duration::from_secs(6), async {
        let net = InMemoryNetwork::new(NetworkConfig {
            delay: Duration::from_millis(25),
        });
        let (x, y, z) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
        let a = Node::open(x.path(), "server", Some(net.clone()))
            .await
            .unwrap();
        let b = Node::open(y.path(), "device", Some(net.clone()))
            .await
            .unwrap();
        let c = Node::open(z.path(), "other", Some(net.clone()))
            .await
            .unwrap();
        let _ = timeout(Duration::from_millis(60), c.ask(a.id())).await;
        sleep(Duration::from_millis(180)).await;
        assert!(!a.reachable(c.id()).await);
        assert!(c.stream(a.id(), Channel::Rpc).await.is_err());
        pair(&a, &b).await;
        let original = a.identity().await;
        drop(a);
        drop(b);
        let a = Node::open(x.path(), "changed", Some(net.clone()))
            .await
            .unwrap();
        let b = Node::open(y.path(), "device", Some(net.clone()))
            .await
            .unwrap();
        assert_eq!(a.identity().await, original);
        a.connect(b.id()).await.unwrap();
        b.connect(a.id()).await.unwrap();
        exchange(&a, &b).await;
        let mut events = a.events();
        net.cut(a.id(), b.id());
        net.cut(b.id(), a.id());
        assert_eq!(events.recv().await.unwrap(), Event::Unreachable(b.id()));
        net.restore(a.id(), b.id());
        a.connect(b.id()).await.unwrap();
        assert_eq!(events.recv().await.unwrap(), Event::Reachable(b.id()));
        let (host, other) = if a.id() > b.id() { (&a, &b) } else { (&b, &a) };
        host.remove(other.id()).await.unwrap();
        sleep(Duration::from_millis(200)).await;
        assert!(!other.reachable(host.id()).await);
        assert!(other.stream(host.id(), Channel::Rpc).await.is_err());
        assert!(host.connect(other.id()).await.is_err());
    })
    .await
    .unwrap()
}
