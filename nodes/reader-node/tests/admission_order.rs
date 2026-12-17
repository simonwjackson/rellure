//! A member's first stream to another member needs both to have admitted
//! each other: a session's handshake checks the group on both sides. So a
//! member that can reach a peer may ask it at once; no extra wait for the
//! peer's admission is needed, and none helps before it.
use reader_node::*;
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout, Duration},
};

async fn join(host: &Node, joiner: &Node) {
    host.introduce(joiner.identity().await).await.unwrap();
    joiner.ask(host.id()).await.unwrap();
    host.admit(&host.waiting().await[0]).await.unwrap();
    host.connect(joiner.id()).await.unwrap();
    while joiner.asking().await.is_some() {
        sleep(Duration::from_millis(5)).await;
    }
}

async fn knows(node: &Node, other: NodeId) -> bool {
    node.members().await.iter().any(|m| m.id == other)
}

#[tokio::test]
async fn a_peer_that_has_not_admitted_a_member_cannot_be_asked_until_it_has() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let dirs = [tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap()];
        let open = |i: usize, name| Node::open(dirs[i].path(), name, Some(net.clone()));
        let server = open(0, "server").await.unwrap();
        let reader = open(1, "reader").await.unwrap();
        let member = open(2, "member").await.unwrap();
        join(&server, &reader).await;

        // The reader is cut off from the server before the member joins:
        // the member learns of the reader, the reader not of the member.
        net.cut(reader.id(), server.id());
        join(&server, &member).await;
        while !knows(&member, reader.id()).await {
            sleep(Duration::from_millis(5)).await;
        }
        assert!(!knows(&reader, member.id()).await);
        assert!(
            reader.connect(member.id()).await.is_err(),
            "not a member to it"
        );
        assert!(member.stream(reader.id(), Channel::Content).await.is_err());

        // Once the reader learns of the member, the member reaches it and
        // its first stream is answered.
        net.restore(reader.id(), server.id());
        member.connect(reader.id()).await.unwrap();
        assert!(
            knows(&reader, member.id()).await,
            "a session means both admitted"
        );
        let mut s = member.stream(reader.id(), Channel::Content).await.unwrap();
        s.send.write_u8(27).await.unwrap();
        let mut incoming = reader.accept().await.unwrap();
        assert_eq!(incoming.peer, member.id());
        assert_eq!(incoming.stream.recv.read_u8().await.unwrap(), 27);
        incoming.stream.send.write_u8(42).await.unwrap();
        assert_eq!(s.recv.read_u8().await.unwrap(), 42);
    })
    .await
    .unwrap();
}
