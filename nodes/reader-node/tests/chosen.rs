use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
async fn expect(nodes: [&Node; 3], item: &str, mut expected: Vec<Record>) {
    expected.sort_by_key(|r| r.version.clone());
    for n in nodes {
        while n.read(&Key::Progress(item.into())).await != expected {
            sleep(Duration::from_millis(5)).await
        }
    }
}
#[tokio::test]
async fn selected_heads_only() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let (a, b, c) = (
            open("a").await.unwrap(),
            open("b").await.unwrap(),
            open("c").await.unwrap(),
        );
        let left = a.write("turn", vec![1]).await.unwrap();
        let right = b.write("turn", vec![2]).await.unwrap();
        let mut three = vec![];
        for n in [&a, &b, &c] {
            three.push(n.write("choice", vec![3]).await.unwrap());
        }
        for n in [&a, &c] {
            b.introduce(n.identity().await).await.unwrap();
            n.ask(b.id()).await.unwrap();
            b.admit(&b.waiting().await[0]).await.unwrap();
            b.connect(n.id()).await.unwrap();
        }
        expect([&a, &b, &c], "turn", vec![left.clone(), right.clone()]).await;
        let next = a
            .write_from("turn", vec![4], std::slice::from_ref(&left))
            .await
            .unwrap()
            .unwrap();
        assert!(a
            .write_from("turn", vec![5], &[left])
            .await
            .unwrap()
            .is_none());
        expect([&a, &b, &c], "turn", vec![next.clone(), right.clone()]).await;
        assert!(c.write_if("turn", vec![6], &[]).await.unwrap().is_none());
        let independent = c.write_from("turn", vec![7], &[]).await.unwrap().unwrap();
        expect([&a, &b, &c], "turn", vec![next, right, independent]).await;
        let first = c.write_from("new", vec![8], &[]).await.unwrap().unwrap();
        expect([&a, &b, &c], "new", vec![first]).await;
        assert!(c.write_if("empty", vec![9], &[]).await.unwrap().is_some());
        expect([&a, &b, &c], "choice", three.clone()).await;
        // Even the author of the unselected place can resolve the displayed pair.
        let choice = c
            .write_from("choice", vec![6], &three[..2])
            .await
            .unwrap()
            .unwrap();
        expect([&a, &b, &c], "choice", vec![choice, three.pop().unwrap()]).await;
    })
    .await
    .unwrap()
}
