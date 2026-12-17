use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};

async fn reconnect(smaller: bool, restart: bool) {
    timeout(Duration::from_secs(6), async {
        let net =
            InMemoryNetwork::new(Default::default()).with_pairing_lifetime(Duration::from_secs(2));
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let (a, b) = (open("a").await.unwrap(), open("b").await.unwrap());
        let (host, reader, name) = if (a.id() < b.id()) == smaller {
            (b, a, "a")
        } else {
            (a, b, "b")
        };
        host.introduce(reader.identity().await).await.unwrap();
        reader.ask(host.id()).await.unwrap();
        net.cut(host.id(), reader.id());
        host.admit(&host.waiting().await[0]).await.unwrap();
        let head = host.write("issue", vec![7]).await.unwrap();
        while reader.join_state().await != JoinState::Expired {
            sleep(Duration::from_millis(10)).await;
        }
        let reader = if restart {
            drop(reader);
            open(name).await.unwrap()
        } else {
            reader
        };
        if restart {
            let _ = timeout(Duration::from_millis(60), reader.ask(host.id())).await;
        }
        net.restore(host.id(), reader.id());
        while reader.join_state().await != JoinState::Joined {
            sleep(Duration::from_millis(10)).await;
        }
        while reader.read(&head.key).await != std::slice::from_ref(&head) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn reader_dials_after_expiry() {
    reconnect(true, false).await
}
#[tokio::test]
async fn host_dials_after_expiry() {
    reconnect(false, false).await
}
#[tokio::test]
async fn restart_and_renew_after_offline_approval() {
    reconnect(true, true).await
}
