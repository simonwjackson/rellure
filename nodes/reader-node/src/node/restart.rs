use super::*;

#[tokio::test]
async fn immediate_reopen_waits_for_an_in_flight_commit() {
    let root = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let open = || Node::open(root.path(), "reader", Some(net.clone()));
    let node = open().await.unwrap();
    let store = node.store().clone();
    let id = node.id();
    let (entered, writing) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    // Stop a real blocking commit exactly where it holds the lease. A cut
    // can cancel the session awaiting this task, but not the commit itself.
    let task = tokio::spawn(async move {
        store
            .update(move |data| {
                let key = Key::Progress("comic".into());
                let head = data.records.write(id, key.clone(), vec![42])?;
                entered.send(head).unwrap();
                resume.blocking_recv().unwrap();
                Ok(((), Some(Event::RecordChanged(key))))
            })
            .await
    });
    let head = writing.await.unwrap();
    task.abort();
    drop(node);
    let reopen = open();
    tokio::pin!(reopen);
    let early = timeout(Duration::from_millis(100), &mut reopen).await;
    release.send(()).unwrap();
    let reopened = match early {
        Ok(result) => result.unwrap(),
        Err(_) => reopen.await.unwrap(),
    };
    assert_eq!(reopened.read(&head.key).await, vec![head]);
}
