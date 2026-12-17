use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};

async fn pause() {
    sleep(Duration::from_millis(5)).await
}
async fn request(host: &Node, n: &Node) -> Waiting {
    host.introduce(n.identity().await).await.unwrap();
    let code = n.ask(host.id()).await.unwrap();
    let w = host.waiting().await.remove(0);
    assert_eq!(code, w.code);
    w
}
#[derive(Clone, Copy)]
enum Case {
    Online,
    Disconnected,
    Race,
    Refusal,
}
async fn scenario(case: Case) {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let (host, phone, tablet, new) = (
            open("host").await.unwrap(),
            open("phone").await.unwrap(),
            open("tablet").await.unwrap(),
            open("new").await.unwrap(),
        );
        for n in [&phone, &tablet] {
            request(&host, n).await;
            host.admit(&host.waiting().await[0]).await.unwrap();
            host.connect(n.id()).await.unwrap();
        }
        for n in [&phone, &tablet] {
            while n.members().await.len() != 3 {
                pause().await
            }
        }
        phone.connect(tablet.id()).await.unwrap();
        let mut events = phone.events();
        let w = request(&host, &new).await;
        while events.recv().await.unwrap() != Event::Waiting(w.clone()) {}
        for n in [&host, &phone, &tablet] {
            while n.waiting().await != std::slice::from_ref(&w) {
                pause().await
            }
            assert!(!n.reachable(new.id()).await);
        }
        if !matches!(case, Case::Online) {
            for n in [&phone, &tablet] {
                net.cut(host.id(), n.id());
                while host.reachable(n.id()).await {
                    pause().await
                }
            }
        }
        if matches!(case, Case::Race) {
            host.refuse(&w).await.unwrap();
        }
        if matches!(case, Case::Refusal) {
            phone.refuse(&w).await.unwrap();
        } else {
            phone.admit(&w).await.unwrap();
        }
        while !tablet.waiting().await.is_empty() {
            pause().await
        }
        if matches!(case, Case::Disconnected) {
            assert_eq!(host.waiting().await, vec![w]);
            assert_eq!(new.asking().await, Some(host.id()));
        }
        for n in [&phone, &tablet] {
            net.restore(host.id(), n.id());
        }
        if matches!(case, Case::Race | Case::Refusal) {
            for n in [&host, &phone, &tablet] {
                while !n.waiting().await.is_empty() || n.members().await.len() != 3 {
                    pause().await
                }
                assert!(n.connect(new.id()).await.is_err());
            }
            assert_eq!(new.asking().await, Some(host.id()));
        } else {
            for n in [&host, &phone, &tablet, &new] {
                while n.members().await.len() != 4 {
                    pause().await
                }
                assert!(n.waiting().await.is_empty());
                assert_eq!(n.members().await, host.members().await);
            }
            assert_eq!(new.asking().await, None);
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn any_member_can_admit() {
    scenario(Case::Online).await
}
#[tokio::test]
async fn admission_survives_host_partition() {
    scenario(Case::Disconnected).await
}
#[tokio::test]
async fn refusal_dominates_old_request() {
    scenario(Case::Refusal).await
}
#[tokio::test]
async fn concurrent_removal_beats_admission() {
    scenario(Case::Race).await
}
