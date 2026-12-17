//! Only verified evidence quarantines a reader. Forged, reader-signed,
//! author-spoofed and revoked markers do nothing; a known library's
//! endorsement counts while it is offline, and waiting evidence applies
//! once its endorser becomes known.
use super::quarantine::{evidence, offline_member, refused_within};
use super::*;

async fn write_marker(s: &Server, id: &str, value: Vec<u8>) {
    let item = comics_rpc::identity_conflict_item(id);
    s.node.write_from(&item, value, &[]).await.unwrap();
}

/// `id` stays open on `l`: a turn still syncs after the markers settled.
async fn still_open(l: &LiveLibrary, shown: &Catalog, id: &str, page: u32) {
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        ready(l.save(id, &content_in(shown, id), turn(page))).await,
        Progress::Synced(turn(page))
    );
}

#[tokio::test]
async fn forged_reader_signed_and_spoofed_markers_do_not_quarantine() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let (phone, _) = s.pair(&a, "Phone").await;
    let shown = ready(phone.catalog()).await;
    // An ordinary reader member, which the server classifies as one.
    let (rogue, _rogue_dir) = reader_member(&s, "Rogue").await;
    // The legacy marker byte for byte, written by the server itself: the
    // record's author proves nothing.
    write_marker(&s, "a", comics_rpc::IDENTITY_CONFLICT_MARKER.to_vec()).await;
    // A genuine library claim beside one the reader invented and endorsed.
    let invented = evidence("a", &s.node, &rogue, &rogue);
    write_marker(&s, "a", invented.clone()).await;
    // The same pair naming the library as endorser, without its signature.
    let mut spoofed: serde_json::Value = serde_json::from_slice(&invented).unwrap();
    spoofed["endorser"] = s.node.id().to_string().into();
    write_marker(&s, "a", serde_json::to_vec(&spoofed).unwrap()).await;
    still_open(&phone, &shown, "a", 2).await;
    // The title stays listed, with its place.
    let catalog = ready(phone.catalog()).await;
    let item = catalog.items.iter().find(|i| i.id == "a").expect("listed");
    assert_eq!(item.progress, Progress::Synced(turn(2)));
}

#[tokio::test]
async fn an_offline_library_endorsement_reaches_the_reader_through_a_member() {
    let s = Server::new().await;
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (phone, p) = s.pair(&a, "Phone").await;
    let (_tablet, t) = s.pair(&b, "Tablet").await;
    link(&phone, t, true).await;
    ready(phone.catalog()).await;
    let (other, _dir) = offline_member(&s, "Other").await;
    // The phone cannot reach the endorsing server; the tablet relays.
    s.cut(&phone, p).await;
    write_marker(&s, "a", evidence("a", &s.node, &other, &s.node)).await;
    refused_within(&phone, "a", Duration::from_secs(10)).await;
}

/// A member that stays online and answers the reader role, so the server
/// classifies it and offers its titles to members.
async fn reader_member(s: &Server, name: &str) -> (Arc<Node>, TempDir) {
    let (node, dir) = offline_member(s, name).await;
    let node = Arc::new(node);
    let serving = node.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok(mut incoming) = serving.accept().await {
            let stream = &mut incoming.stream;
            let Ok(n) = stream.recv.read_u32().await else {
                continue;
            };
            let mut path = vec![0; n as usize];
            if stream.recv.read_exact(&mut path).await.is_err() {
                continue;
            }
            let body: &[u8] = if path == comics_rpc::MIRROR_ROLE_PATH.as_bytes() {
                comics_rpc::READER_ROLE
            } else {
                &[]
            };
            let status = if body.is_empty() { 404 } else { 200 };
            let _ = stream.send.write_u16(status).await;
            let _ = stream.send.write_u64(body.len() as u64).await;
            let _ = stream.send.write_all(body).await;
            let _ = stream.send.shutdown().await;
        }
    });
    (node, dir)
}

#[tokio::test]
async fn evidence_waits_for_its_endorser_to_be_known_as_a_library() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let (phone, _) = s.pair(&a, "Phone").await;
    let (other, _dir) = reader_member(&s, "Other").await;
    // A member that is no library to the phone endorses: nothing happens.
    write_marker(&s, "b", evidence("b", &s.node, &other, &other)).await;
    // The server endorses before the phone knows it as a library.
    write_marker(&s, "a", evidence("a", &s.node, &other, &s.node)).await;
    sleep(Duration::from_millis(500)).await;
    assert_ne!(
        answer(phone.progress("a", "")).await,
        Err(Failure::Unavailable),
        "membership alone does not authorise the endorser"
    );
    // A complete catalog from the server makes it a known library, and the
    // waiting evidence applies.
    let shown = ready(phone.catalog()).await;
    refused_within(&phone, "a", Duration::from_secs(5)).await;
    still_open(&phone, &shown, "b", 1).await;
}

#[tokio::test]
async fn a_removed_origin_lifts_a_received_mark_but_not_an_explicit_quarantine() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let (phone, p) = s.pair(&a, "Phone").await;
    let shown = ready(phone.catalog()).await;
    let (kept, _kept_dir) = offline_member(&s, "Kept").await;
    let (gone, _gone_dir) = offline_member(&s, "Gone").await;
    ready(phone.quarantine(vec!["b".to_owned()])).await;

    // Evidence that names an origin removed before it arrives does nothing.
    let stale = evidence("a", &s.node, &gone, &s.node);
    s.node.remove(gone.id()).await.unwrap();
    write_marker(&s, "a", stale).await;
    still_open(&phone, &shown, "a", 1).await;

    // Marked while both origins are members.
    write_marker(&s, "a", evidence("a", &s.node, &kept, &s.node)).await;
    refused_within(&phone, "a", Duration::from_secs(5)).await;

    // An origin leaves: the received mark is revalidated and lifted.
    s.node.remove(kept.id()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while answer(phone.progress("a", &content_in(&shown, "a")))
            .await
            .is_err()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the mark is lifted");
    assert_eq!(
        answer(phone.progress("b", "")).await,
        Err(Failure::Unavailable),
        "an explicit quarantine stays"
    );

    // An offline restart derives the same from the record store.
    drop(phone);
    s.net.cut(p, s.node.id());
    let phone = s.device(&a);
    assert!(answer(phone.progress("a", &content_in(&shown, "a")))
        .await
        .is_ok());
    assert_eq!(
        answer(phone.progress("b", "")).await,
        Err(Failure::Unavailable)
    );
}
