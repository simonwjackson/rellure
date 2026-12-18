//! A paired reader adds a file over the member-only Upload channel; a
//! device that never joined cannot even open the stream.
use super::progress::pair;
use super::*;
use comics_rpc::upload::{UploadOutcome, UploadRequest};
use std::io::Write as _;

async fn upload(server: &Server, device: &Node, name: &str, bytes: &[u8]) -> UploadOutcome {
    let header = serde_json::to_vec(&UploadRequest {
        name: name.into(),
        size: bytes.len() as u64,
    })
    .unwrap();
    let mut stream = server.stream(device, Channel::Upload, &header).await;
    stream.send.write_all(bytes).await.unwrap();
    stream.send.shutdown().await.unwrap();
    let mut reply = vec![0; stream.recv.read_u32().await.unwrap() as usize];
    stream.recv.read_exact(&mut reply).await.unwrap();
    serde_json::from_slice(&reply).unwrap()
}

fn comic() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let mut archive = zip::ZipWriter::new(&mut bytes);
    archive
        .start_file("001.png", zip::write::SimpleFileOptions::default())
        .unwrap();
    archive.write_all(b"a new page").unwrap();
    archive.finish().unwrap();
    bytes.into_inner()
}

#[tokio::test]
async fn a_member_adds_a_comic_to_the_library() {
    timeout(Duration::from_secs(15), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let device = reader(&dir.path().join("device"), "Alpha", &net).await;
        pair(&server, &device).await;

        let outcome = upload(&server, &device, "Kelp Street 7.cbz", &comic()).await;

        assert_eq!(
            outcome,
            UploadOutcome::Added {
                name: "Kelp Street 7.cbz".into()
            }
        );
        let stored = dir.path().join("library/Kelp Street 7.cbz");
        assert_eq!(std::fs::read(stored).unwrap(), comic());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_device_that_never_joined_cannot_upload() {
    timeout(Duration::from_secs(15), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let stranger = reader(&dir.path().join("stranger"), "Stranger", &net).await;

        let refused = stranger.stream(server.node.id(), Channel::Upload).await;

        assert!(refused.is_err());
        assert!(!dir.path().join("library/Kelp Street 7.cbz").exists());
    })
    .await
    .unwrap();
}
