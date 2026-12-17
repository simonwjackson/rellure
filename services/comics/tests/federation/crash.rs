use super::*;
use std::fs;

#[tokio::test]
async fn restart_replays_node_commit_after_web_projection_failed() {
    timeout(Duration::from_secs(15), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let key = Key::Progress("issue".into());
        let write = |page, revision| {
            json!({
                "bookId":"issue", "page":page, "baseRevision":revision, "deviceId":"web"
            })
        };
        let first = server.web("position.write", write(2, 0)).await;
        assert_eq!(first["outcome"]["status"], "accepted");

        // The server (Zulu) sorts before ZuluPhone. Keep the phone's unseen
        // head across both the interrupted write and startup reconciliation.
        let phone = reader(&dir.path().join("phone"), "ZuluPhone", &net).await;
        let mut place = first["outcome"]["value"].clone();
        // `committed` belongs to the write reply, never to a stored place.
        assert_eq!(
            place.as_object_mut().unwrap().remove("committed"),
            Some(json!(true))
        );
        place["page"] = json!(8);
        place["revision"] = json!(0);
        place["deviceId"] = json!(phone.id().to_string());
        let hidden = phone
            .write("issue", serde_json::to_vec(&place).unwrap())
            .await
            .unwrap();
        progress::pair(&server, &phone).await;
        let query = json!({"bookId":"issue"});
        loop {
            let read = server.web("position.read", query.clone()).await;
            if read["outcome"]["value"]["revision"] == 2 {
                assert_eq!(read["outcome"]["value"]["page"], 2);
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        net.cut(server.node.id(), phone.id());

        // Fail the real atomic replacement, including retries by the event
        // consumer. The independent node directory remains writable.
        let file = server.state.cache_root.join("proseql/reader.json");
        let saved = file.with_extension("saved");
        fs::rename(&file, &saved).unwrap();
        fs::create_dir(&file).unwrap();
        let reply = server.web("position.write", write(4, 2)).await;
        assert_eq!(reply["outcome"]["status"], "unavailable");
        let heads = server.node.read(&key).await;
        assert_eq!(heads.len(), 2);
        assert!(heads.contains(&hidden));
        let turn = heads.iter().find(|r| r.author == server.node.id()).unwrap();
        let committed: comics_rpc::RpcPosition = serde_json::from_slice(&turn.value).unwrap();
        assert_eq!(committed.page, 4);
        assert!(server.reader.close().is_err(), "final flush must fail too");
        server.stop().await;
        fs::remove_dir(&file).unwrap();
        fs::rename(&saved, &file).unwrap();

        let db = ReaderStateDatabase::open(file).unwrap();
        let stale = Positions::from_database(&db).get("issue").unwrap();
        assert_eq!((stale.page, stale.revision), (2, 2));
        db.close().unwrap();
        let reopened = Server::start(dir.path(), &net).await;
        let read = reopened.web("position.read", query).await;
        assert_eq!(read["outcome"]["value"]["page"], 4);
        assert_eq!(read["outcome"]["value"]["revision"], 3);
        assert_eq!(reopened.node.read(&key).await, heads);
    })
    .await
    .unwrap();
}
