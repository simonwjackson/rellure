use reader_node::*;
use tempfile::tempdir;
use tokio::time::{timeout, Duration};
#[tokio::test]
async fn pending_codes_survive_both_restarts_and_approval_is_specific() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = open("host").await.unwrap();
        let a = open("a").await.unwrap();
        let b = open("b").await.unwrap();
        host.introduce(a.identity().await).await.unwrap();
        let code = a.ask(host.id()).await.unwrap();
        let entry = host.waiting().await.remove(0);
        assert_eq!(entry.code, code);
        assert_eq!(code.len(), 6);
        drop(a);
        let a = open("a").await.unwrap();
        assert_eq!(a.join_code().await.as_ref(), Some(&code));
        drop(host);
        let host = open("host").await.unwrap();
        assert_eq!(host.waiting().await[0], entry);
        host.introduce(b.identity().await).await.unwrap();
        let second = b.ask(host.id()).await.unwrap();
        host.admit(&entry).await.unwrap();
        host.connect(a.id()).await.unwrap();
        let pending = host.waiting().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].code, second);
        assert_eq!(pending[0].member.id, b.id());
        assert!(host.connect(b.id()).await.is_err());
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn forged_introduction_cannot_create_waiting_entry() {
    let net = InMemoryNetwork::new(Default::default());
    let root = tempdir().unwrap();
    let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
    let host = open("host").await.unwrap();
    let victim = open("victim").await.unwrap();
    let impostor = open("impostor").await.unwrap();
    host.introduce(victim.identity().await).await.unwrap();
    assert!(host.waiting().await.is_empty());
    let _ = timeout(Duration::from_millis(200), impostor.ask(host.id())).await;
    assert!(host.waiting().await.is_empty());
}
#[tokio::test]
async fn refusal_and_retry_use_different_codes() {
    timeout(Duration::from_secs(6), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = open("host").await.unwrap();
        let n = open("n").await.unwrap();
        host.introduce(n.identity().await).await.unwrap();
        let first = n.ask(host.id()).await.unwrap();
        let old = host.waiting().await.remove(0);
        host.refuse(&old).await.unwrap();
        while n.join_state().await != JoinState::Refused {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        host.introduce(n.identity().await).await.unwrap();
        let next = n.ask(host.id()).await.unwrap();
        assert_ne!(first, next);
        assert!(host.admit(&old).await.is_err());
        assert_eq!(host.waiting().await[0].code, next);
    })
    .await
    .unwrap()
}
