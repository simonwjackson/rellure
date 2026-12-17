use reader_node::*;
#[tokio::test]
async fn one_writer_per_directory() {
    let root = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let open = || Node::open(root.path(), "reader", Some(net.clone()));
    let first = open().await.unwrap();
    let head = first.write("item", vec![1]).await.unwrap();
    let state = std::fs::read(root.path().join("state.json")).unwrap();
    let err = open().await.err().expect("second writer should fail");
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(
        state,
        std::fs::read(root.path().join("state.json")).unwrap()
    );
    assert_eq!(first.read(&head.key).await, vec![head]);
    drop(first);
    open().await.unwrap();
}
