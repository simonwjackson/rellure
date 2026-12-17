use super::*;

const ITEM: &str = "issue";
fn key() -> Key {
    Key::Progress(ITEM.into())
}
fn decode(r: &reader_node::Record) -> Value {
    serde_json::from_slice(&r.value).unwrap()
}
pub(super) async fn write(server: &Server, page: u32, revision: u64) -> Value {
    let result = server
        .web(
            "position.write",
            json!({"bookId":ITEM,"page":page,"baseRevision":revision,"deviceId":"web"}),
        )
        .await;
    assert_eq!(result["outcome"]["status"], "accepted", "{result}");
    result["outcome"]["value"].clone()
}
pub(super) async fn wait_page(server: &Server, page: u32) -> u64 {
    loop {
        let result = server.web("position.read", json!({"bookId":ITEM})).await;
        let p = &result["outcome"]["value"];
        if p["page"] == page {
            return p["revision"].as_u64().unwrap();
        }
        sleep(Duration::from_millis(5)).await;
    }
}
pub(super) async fn pair(server: &Server, device: &Node) {
    server.introduce(device).await;
    server
        .node
        .admit(&server.node.waiting().await[0])
        .await
        .unwrap();
    server.connect(device).await;
}

#[tokio::test]
async fn web_and_member_progress_and_kept_pair_across_restart() {
    timeout(Duration::from_secs(15), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let device = reader(&dir.path().join("device"), "Alpha", &net).await;
        pair(&server, &device).await;
        let mut position = write(&server, 2, 0).await;
        while device.read(&key()).await.is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
        let first = device.read(&key()).await.remove(0);
        assert_eq!(first.version[&server.node.id()], 1);
        assert_eq!(decode(&first)["deviceId"], server.node.id().to_string());
        assert_eq!(decode(&first)["page"], position["page"]);
        position["revision"] = json!(0);
        position["deviceId"] = json!(device.id().to_string());
        position["page"] = json!(3);
        device
            .write(ITEM, serde_json::to_vec(&position).unwrap())
            .await
            .unwrap();
        let revision = wait_page(&server, 3).await;
        assert_eq!(revision, 2);
        net.cut(server.node.id(), device.id());
        while server.node.reachable(device.id()).await {
            sleep(Duration::from_millis(5)).await;
        }
        write(&server, 4, revision).await;
        let hidden = server.node.read(&key()).await.remove(0);
        position["page"] = json!(5);
        device
            .write(ITEM, serde_json::to_vec(&position).unwrap())
            .await
            .unwrap();
        net.restore(server.node.id(), device.id());
        let rev = wait_page(&server, 5).await;
        assert!(rev > revision);
        let pair = server.node.read(&key()).await;
        assert_eq!(pair.len(), 2);
        assert!(pair.contains(&hidden));
        server.stop().await;
        let server = Server::start(dir.path(), &net).await;
        assert_eq!(wait_page(&server, 5).await, rev);
        assert_eq!(server.node.read(&key()).await, pair);
        write(&server, 6, rev).await;
        let current = server.node.read(&key()).await;
        assert_eq!(current.len(), 2);
        assert!(current.contains(&hidden));
        assert!(current
            .iter()
            .any(|head| head.author == server.node.id() && decode(head)["page"] == 6));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn member_record_arriving_during_web_request_is_not_consumed() {
    timeout(Duration::from_secs(15), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let device = reader(&dir.path().join("device"), "Alpha", &net).await;
        pair(&server, &device).await;
        net.cut(server.node.id(), device.id());
        while device.reachable(server.node.id()).await {
            sleep(Duration::from_millis(5)).await;
        }
        let mut p = write(&server, 2, 0).await;
        p["page"] = json!(7);
        let other = device
            .write(ITEM, serde_json::to_vec(&p).unwrap())
            .await
            .unwrap();
        // Stop the real web request at the reader database, but let sync
        // commit the independent head before the web writer gets the lock.
        let runtime = server.reader.runtime();
        let (acquired, locked) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let hold = tokio::task::spawn_blocking(move || {
            runtime.read(|_| {
                acquired.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(8)).unwrap();
                Ok(())
            })
        });
        locked.await.unwrap();
        let request = server.web(
            "position.write",
            json!({"bookId":ITEM,"page":4,"baseRevision":1,"deviceId":"web"}),
        );
        tokio::pin!(request);
        assert!(timeout(Duration::from_millis(50), &mut request)
            .await
            .is_err());
        net.restore(server.node.id(), device.id());
        while server.node.read(&key()).await.len() != 2 {
            sleep(Duration::from_millis(5)).await;
        }
        release.send(()).unwrap();
        hold.await.unwrap().unwrap();
        let reply = request.await;
        let heads = server.node.read(&key()).await;
        assert!(heads.contains(&other));
        assert_eq!(heads.len(), 2);
        match reply["outcome"]["status"].as_str().unwrap() {
            "accepted" => assert!(heads.iter().any(|r| decode(r)["page"] == 4)),
            "conflict" => assert_eq!(reply["outcome"]["value"]["yours"], 4),
            _ => panic!("{reply}"),
        }
        wait_page(&server, 7).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn prose_locator_is_bidirectional() {
    timeout(Duration::from_secs(15),async {
        let dir=tempdir().unwrap();
        let net=InMemoryNetwork::new(Default::default());
        let server=Server::start(dir.path(),&net).await;
        let device=reader(&dir.path().join("device"),"Phone",&net).await;
        pair(&server,&device).await;
        let books=server.web("books.list",json!({})).await;
        let publication=&books["outcome"]["value"]["publications"][0];
        let id=publication["id"].as_str().unwrap();
        let key=Key::Progress(id.to_string());
        let request=json!({"bookId":id,"generation":publication["generation"]});
        let opened=server.web("publication.open",request.clone()).await;
        let resource=&opened["outcome"]["value"]["manifest"]["readingOrder"][0];
        let result=server.web("book.position.write",json!({"bookId":id,"generation":publication["generation"],"resource":resource,"selector":"body","characterOffset":0,"textContext":"","resourceProgression":0.25,"wholeBookProgression":0.25,"deviceId":"web"})).await;
        assert_eq!(result["outcome"]["status"],"accepted","{result}");
        while device.read(&key).await.is_empty(){sleep(Duration::from_millis(5)).await;}
        let mut position=decode(&device.read(&key).await[0]);
        assert_eq!(position["locator"],result["outcome"]["value"]["locator"]);
        assert_eq!(position["deviceId"],server.node.id().to_string());
        position["deviceId"]=json!(device.id().to_string());
        position["locator"]["characterOffset"]=json!(42);
        device.write(id,serde_json::to_vec(&position).unwrap()).await.unwrap();
        loop {
            let result=server.web("book.position.read",request.clone()).await;
            let value=&result["outcome"]["value"];
            if value["revision"]==2{assert_eq!(value["locator"]["characterOffset"],42);break;}
            sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
}
