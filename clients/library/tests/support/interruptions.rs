use super::*;
use comics_rpc::*;
use reader_node::Channel;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Notify,
};
#[derive(Default)]
struct Config {
    manifest: Notify,
    release: Notify,
    started: Notify,
}
struct InMemoryMember;
impl InMemoryMember {
    fn serve(server: &Server, config: Arc<Config>) -> JoinHandle<()> {
        let node = server.node.clone();
        let state = server.state.clone();
        tokio::spawn(async move {
            loop {
                let request = node.accept().await.unwrap();
                let mut stream = request.stream;
                let n = stream.recv.read_u32().await.unwrap();
                let mut body = vec![0; n as usize];
                stream.recv.read_exact(&mut body).await.unwrap();
                match request.channel {
                    Channel::Rpc => {
                        let mut response = comics_server::rpc::dispatch::dispatch(
                            &state,
                            serde_json::from_slice(&body).unwrap(),
                        );
                        if let RpcResponse::BookOpen(BookOpenOutcome::Ready(book)) = &mut response {
                            for p in &mut book.pages {
                                p.panels = RpcPanels::NotTrusted;
                            }
                            book.pages[0].panels = RpcPanels::Trusted(vec![RpcPanelBox {
                                x: 0.,
                                y: 0.,
                                w: 1.,
                                h: 1.,
                            }]);
                            config.manifest.notify_one();
                            config.release.notified().await;
                        }
                        let data = serde_json::to_vec(&response).unwrap();
                        stream.send.write_u32(data.len() as u32).await.unwrap();
                        stream.send.write_all(&data).await.unwrap();
                    }
                    Channel::Content => {
                        stream.send.write_u16(200).await.unwrap();
                        stream.send.write_u64(4096).await.unwrap();
                        stream.send.write_all(&[0; 128]).await.unwrap();
                        config.started.notify_one();
                        std::future::pending::<()>().await;
                    }
                    _ => (),
                }
            }
        })
    }
}
#[tokio::test]
async fn late_manifest_and_partial_download_do_not_block_or_corrupt_saves() {
    let mut s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (l, id) = s.pair(&d, "Phone").await;
    let shown = ready(l.catalog()).await;
    assert_eq!(
        ready(l.manifest("a", &seen(l.catalog(), "a").await)).await[0].panels,
        Panels::NotAnalysed
    );
    s.task.abort();
    let _ = (&mut s.task).await;
    let config = Arc::new(Config::default());
    s.task = InMemoryMember::serve(&s, config.clone());
    let late = l.manifest("a", &seen(l.catalog(), "a").await);
    timeout(Duration::from_secs(4), config.manifest.notified())
        .await
        .unwrap();
    ready(l.save("a", &content_in(&shown, "a"), turn(3))).await;
    config.release.notify_one();
    let analysed = ready(late).await;
    assert!(matches!(analysed[0].panels, Panels::Trusted(_)));
    let downloading = l.page("a", &seen(l.catalog(), "a").await, 1);
    timeout(Duration::from_secs(4), config.started.notified())
        .await
        .unwrap();
    s.cut(&l, id).await;
    assert_eq!(answer(downloading).await, Err(Failure::NotOnDevice));
    drop(l);
    let l = s.device(&d);
    assert_eq!(
        ready(l.manifest("a", &seen(l.catalog(), "a").await)).await,
        analysed
    );
    assert_eq!(
        answer(l.page("a", &seen(l.catalog(), "a").await, 1)).await,
        Err(Failure::NotOnDevice)
    );
    assert_eq!(
        ready(l.progress("a", &seen(l.catalog(), "a").await)).await,
        Progress::Synced(turn(3))
    );
}
#[tokio::test]
async fn failed_disk_commit_can_be_retried_after_restart() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (l, id) = s.pair(&d, "Phone").await;
    let shown = ready(l.catalog()).await;
    s.cut(&l, id).await;
    let file = d.path().join("node/state.json");
    let saved = file.with_extension("saved");
    fs::rename(&file, &saved).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(
        answer(l.save("a", &content_in(&shown, "a"), turn(2))).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(
        ready(l.progress("a", &seen(l.catalog(), "a").await)).await,
        Progress::Unread
    );
    drop(l);
    fs::remove_dir(&file).unwrap();
    fs::rename(saved, file).unwrap();
    let l = s.device(&d);
    assert_eq!(
        ready(l.save("a", &content_in(&shown, "a"), turn(2))).await,
        Progress::Synced(turn(2))
    );
}
