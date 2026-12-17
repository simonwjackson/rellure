use super::legacy_policy::content_of;
use super::*;
use comics_rpc::{BoundRecord, RpcBookPosition, RpcBookPositionLocator, RpcPosition, RpcRevision};

/// A place as the native reader replicates it: bound to the bytes it read.
fn bound<T: serde::Serialize>(place: &T, original: &Path) -> Vec<u8> {
    serde_json::to_vec(&BoundRecord {
        place,
        content_version: Some(content_of(original)),
    })
    .unwrap()
}

#[tokio::test]
async fn existing_web_place_is_seeded_once_without_changing_the_revision() {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let reader = ReaderStateDatabase::open(dir.path().join("cache/proseql/reader.json")).unwrap();
    let positions = Positions::from_database(&reader);
    positions
        .write(
            "imported",
            comics_server::model::PositionWrite {
                page: 3,
                device_id: "web".into(),
                base_revision: None,
                force: false,
            },
        )
        .unwrap();
    reader.close().unwrap();
    let server = Server::start(dir.path(), &net).await;
    let key = Key::Progress("imported".into());
    let heads = server.node.read(&key).await;
    assert_eq!(heads.len(), 1);
    let p: RpcPosition = serde_json::from_slice(&heads[0].value).unwrap();
    assert_eq!(p.page, 3);
    assert_eq!(p.device_id, server.node.id().to_string());
    server.stop().await;
    let server = Server::start(dir.path(), &net).await;
    assert_eq!(server.node.read(&key).await, heads);
    assert_eq!(server.state.positions.get("imported").unwrap().revision, 1);
}

#[tokio::test]
async fn native_progress_uses_server_revision_and_coordinates() {
    timeout(Duration::from_secs(10), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let device = reader(&dir.path().join("device"), "Phone", &net).await;
        progress::pair(&server, &device).await;
        let catalog = server.web("library.snapshot", json!({})).await;
        let comic = catalog["outcome"]["value"][0]["book"]["id"]
            .as_str()
            .unwrap();
        let position = RpcPosition {
            book_id: comic.into(),
            page: 1,
            revision: RpcRevision(0),
            pipeline_version: 0,
            device_id: device.id().to_string(),
            updated_at: "2026-12-16T14:02:00Z".into(),
        };
        let library = dir.path().join("library");
        device
            .write(comic, bound(&position, &library.join("Issue.cbz")))
            .await
            .unwrap();
        let books = server.web("books.list", json!({})).await;
        let publication = &books["outcome"]["value"]["publications"][0];
        let id = publication["id"].as_str().unwrap();
        let generation = publication["generation"].as_str().unwrap();
        let request = json!({"bookId":id,"generation":generation});
        let opened = server.web("publication.open", request.clone()).await;
        let resource = opened["outcome"]["value"]["manifest"]["readingOrder"][0]
            .as_str()
            .unwrap();
        let place = RpcBookPosition {
            book_id: id.into(),
            revision: RpcRevision(0),
            device_id: device.id().to_string(),
            updated_at: "2026-12-16T14:03:00Z".into(),
            locator: RpcBookPositionLocator {
                generation: generation.into(),
                resource: resource.into(),
                selector: r#"[data-native-share="0.5"]"#.into(),
                character_offset: 0,
                text_context: String::new(),
                resource_progression: 0.5,
                chapter_label: None,
                chapter_href: Some(resource.into()),
                whole_book_progression: 0.25,
            },
        };
        device
            .write(id, bound(&place, &library.join("Novel.epub")))
            .await
            .unwrap();
        loop {
            let c = server.web("position.read", json!({"bookId":comic})).await;
            let b = server.web("book.position.read", request.clone()).await;
            let comic_value = &c["outcome"]["value"];
            let book_value = &b["outcome"]["value"];
            if comic_value["revision"] == 1 && book_value["revision"] == 1 {
                assert_eq!(comic_value["page"], 1);
                assert_eq!(
                    comic_value["pipelineVersion"],
                    comics_server::ingest::PIPELINE_VERSION
                );
                assert_eq!(comic_value["deviceId"], position.device_id);
                assert_eq!(book_value["deviceId"], place.device_id);
                assert_eq!(
                    book_value["locator"],
                    serde_json::to_value(place.locator).unwrap()
                );
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
