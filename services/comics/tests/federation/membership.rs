use super::*;
#[tokio::test]
async fn another_member_can_approve_the_web_introduction() {
    timeout(Duration::from_secs(10), async {
        let dir = tempdir().unwrap();
        let network = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &network).await;
        // Members that prove they hold no library, as the native reader does.
        let phone = reader(&dir.path().join("phone"), "Phone", &network).await;
        server.introduce(&phone).await;
        server
            .node
            .admit(&server.node.waiting().await[0])
            .await
            .unwrap();
        server.connect(&phone).await;
        let tablet = reader(&dir.path().join("tablet"), "Tablet", &network).await;
        let code = server.introduce(&tablet).await;
        while phone.waiting().await.is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(phone.waiting().await[0].code, code);
        phone.admit(&phone.waiting().await[0]).await.unwrap();
        while tablet.join_state().await != reader_node::JoinState::Joined {
            sleep(Duration::from_millis(5)).await;
        }
        server.connect(&tablet).await;
        assert!(server.node.waiting().await.is_empty());
        assert!(server
            .node
            .members()
            .await
            .iter()
            .any(|m| m.id == tablet.id()));
        let catalog = server.checked_catalog(&tablet).await;
        assert!(catalog[0]["book"]["id"].is_string());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn private_introduction_restart_cli_and_member_streams() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let network = InMemoryNetwork::new(NetworkConfig {
            delay: Duration::from_millis(3),
        });
        let device = reader(&dir.path().join("device"), "Phone", &network).await;
        let server = Server::start(dir.path(), &network).await;
        let code = server.introduce(&device).await;
        let id = server.node.id();
        for channel in [Channel::Rpc, Channel::Content, Channel::Records] {
            assert!(device.stream(id, channel).await.is_err());
        }
        assert!(server.node.connect(device.id()).await.is_err());
        server.stop().await;
        let server = Server::start(dir.path(), &network).await;
        assert_eq!(server.node.id(), id);
        assert_eq!(device.join_code().await.as_ref(), Some(&code));
        assert_eq!(server.node.waiting().await[0].code, code);
        assert!(server.cli(&["show"]).await.contains(&id.to_string()));
        assert!(server.cli(&["waiting"]).await.contains(&code));
        server.cli(&["admit", &code]).await;
        server.connect(&device).await;
        assert!(server.cli(&["members"]).await.contains("reachable\tPhone"));
        server.cli(&["rename", "Shelf"]).await;
        assert!(server.cli(&["show"]).await.contains("Shelf"));
        let catalog = server.checked_catalog(&device).await;
        let book = &catalog[0]["book"];
        let opened = server
            .rpc(&device, "book.open", json!({"bookId":book["id"]}))
            .await;
        let page = server
            .content(&device, opened["pages"][0]["src"].as_str().unwrap(), 200)
            .await;
        assert_eq!(image::load_from_memory(&page).unwrap().height(), 60);
        assert_eq!(
            page,
            server
                .content(&device, book["cover"].as_str().unwrap(), 200)
                .await
        );
        let books = server.rpc(&device, "books.list", json!({})).await;
        let publication = &books["publications"][0];
        let mut request =
            json!({"bookId":publication["id"],"generation":publication["generation"]});
        let opened = server
            .rpc(&device, "publication.open", request.clone())
            .await;
        request["resource"] = opened["manifest"]["readingOrder"][0].clone();
        let chapter = server.rpc(&device, "book.chapter", request).await;
        assert_eq!(chapter[1]["kind"], "firstParagraph");
        assert!(!server
            .content(&device, publication["cover"].as_str().unwrap(), 200)
            .await
            .is_empty());
        server.content(&device, "/node/key", 404).await;
        let mut stream = device.stream(id, Channel::Rpc).await.unwrap();
        stream.send.write_u32(512).await.unwrap();
        stream.send.write_all(b"{").await.unwrap();
        network.cut(id, device.id());
        assert!(stream.recv.read_u32().await.is_err());
        while device.reachable(id).await {
            sleep(Duration::from_millis(5)).await;
        }
        network.restore(id, device.id());
        server.connect(&device).await;
        server.rpc(&device, "library.snapshot", json!({})).await;
        server.cli(&["remove", &device.id().to_string()]).await;
        assert!(!server.cli(&["members"]).await.contains("Phone"));
    })
    .await
    .unwrap();
}
