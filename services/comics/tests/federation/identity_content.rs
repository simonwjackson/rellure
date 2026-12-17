//! Places carry the content version of the file they were written for, and
//! apply only to a title with the same bytes.
use super::identity::{page, place, same_size, shared_id, SHARED};
use super::progress::pair;
use super::*;

fn content_of(path: &Path) -> String {
    let digest = blake3::hash(&std::fs::read(path).unwrap()).to_hex();
    format!("b3:{}", &digest[..32])
}

#[tokio::test]
async fn a_place_names_its_bytes_and_a_mismatch_never_applies() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        for side in ["a", "b"] {
            same_size(&dir.path().join(side).join("library").join(SHARED), 1);
        }
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = Server::start(&dir.path().join("b"), &net).await;
        let id = shared_id(&a);
        let version = content_of(&dir.path().join("a/library").join(SHARED));
        pair(&a, &b.node).await;
        place(&b, &id, 4).await;
        let reached = timeout(Duration::from_secs(10), async {
            while page(&a, &id).await != 4 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "the same bytes share the place");
        let heads = a.node.read(&Key::Progress(id.clone())).await;
        let written: Value = serde_json::from_slice(&heads[0].value).unwrap();
        assert_eq!(written["contentVersion"], json!(version), "{written}");

        // B, a member with evidence, carries a place for other bytes: it
        // must not apply, although B's unversioned places would.
        let mut other = written.clone();
        other["page"] = json!(9);
        other["contentVersion"] = json!(format!("b3:{}", "0".repeat(32)));
        let bytes = serde_json::to_vec(&other).unwrap();
        b.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        let key = Key::Progress(id.clone());
        let synced = timeout(Duration::from_secs(10), async {
            while a.node.read(&key).await.len() < 2 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(synced.is_ok());
        sleep(Duration::from_millis(500)).await;
        assert_eq!(
            page(&a, &id).await,
            4,
            "a mismatched content version never binds"
        );
    })
    .await
    .unwrap();
}
