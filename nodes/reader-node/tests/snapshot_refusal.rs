use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
async fn stale(replaced: bool) {
    timeout(Duration::from_secs(8), async {
        let net =
            InMemoryNetwork::new(Default::default()).with_pairing_lifetime(Duration::from_secs(2));
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = open("host").await.unwrap();
        let n = open("reader").await.unwrap();
        host.introduce(n.identity().await).await.unwrap();
        n.ask(host.id()).await.unwrap();
        let shown = host.waiting().await.remove(0);
        if replaced {
            while n.join_state().await != JoinState::Expired {
                sleep(Duration::from_millis(5)).await;
            }
            assert!(host.admit(&shown).await.is_err());
            n.ask(host.id()).await.unwrap();
        } else {
            host.admit(&shown).await.unwrap();
        }
        let before = host.records().await;
        assert_eq!(
            host.refuse(&shown).await.unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(host.records().await, before);
        if replaced {
            let current = host.waiting().await.remove(0);
            assert_ne!(shown, current);
            host.refuse(&current).await.unwrap();
            while n.join_state().await != JoinState::Refused {
                sleep(Duration::from_millis(5)).await;
            }
        } else {
            host.connect(n.id()).await.unwrap();
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn refusal_cannot_revoke_admission() {
    stale(false).await
}
#[tokio::test]
async fn refusal_cannot_dismiss_new_attempt() {
    stale(true).await
}
