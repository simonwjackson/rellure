//! Narration against the real server with its deterministic synthesis
//! worker, and a second holder: a real member node that relays to the same
//! server state and answers as configured.
use super::*;
use comics_rpc::*;
use comics_server::narration::{cache::load_window, identity::EngineDescriptor};
use reader_node::Channel;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The worker answers every sentence with the same 10 ms of silence, so a
/// window's bytes depend only on how many sentences it holds.
const WORKER: &str = r##"#!__SHELL__
set -u
while IFS= read -r request; do
output=$(printf '%s' "$request" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
request_id=$(printf '%s' "$request" | sed -n 's/.*"requestId":"\([^"]*\)".*/\1/p')
voice=$(printf '%s' "$request" | sed -n 's/.*"voice":"\([^"]*\)".*/\1/p')
printf '\x52\x49\x46\x46\x04\x02\x00\x00\x57\x41\x56\x45\x66\x6d\x74\x20\x10\x00\x00\x00\x01\x00\x01\x00\xc0\x5d\x00\x00\x80\xbb\x00\x00\x02\x00\x10\x00\x64\x61\x74\x61\xe0\x01\x00\x00' > "$output"
dd if=/dev/zero bs=480 count=1 status=none >> "$output"
printf '{"protocol":"kokoro-worker-v1","requestId":"%s","status":"ready","engine":{"modelRevision":"test-revision","modelDigest":"test-model","voice":"%s","voiceDigest":"test-voice","languageCode":"a","sampleRate":24000,"format":"wav-pcm16-mono"}}\n' "$request_id" "$voice"
done
"##;

pub(super) fn coordinator(cache: &Path, catalog: Arc<CatalogStore>) -> Arc<NarrationCoordinator> {
    use std::os::unix::fs::PermissionsExt;
    let worker = cache.join("narration-worker");
    let shell = std::env::var("SHELL").expect("tests need an absolute shell path");
    fs::write(&worker, WORKER.replace("__SHELL__", &shell)).unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    NarrationCoordinator::start(
        cache.to_owned(),
        worker,
        vec![EngineDescriptor::bella(
            "test-revision",
            "test-model",
            "test-voice",
        )],
        catalog,
        comics_server::narration::cache::DEFAULT_NARRATION_CACHE_BYTES,
        "ffmpeg".into(),
    )
}

const CHAPTER: &str = "<h1>Chapter One</h1>\
    <p>The first sentence is short. The second one follows it. A third waits.</p>";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    /// Relay every request to the server state.
    Relay,
    /// Never answer the timeline.
    SilentTimeline,
    /// Relay, then flip one byte of the window.
    Corrupt,
    /// Relay, then send the window one byte short, with an honest length.
    Short,
    /// Relay, but name a media path outside this generation's windows.
    Elsewhere,
    /// Answer every prepare as stale.
    Stale,
    /// Relay, but name the window under another content version of the
    /// same generation, as a holder of a substituted file would.
    OtherVersion,
    /// Answer every prepare as still queued.
    Queued,
    /// Relay, but name another version of the same generation on the
    /// timeline, as a holder of a substituted file would.
    TimelineOtherVersion,
    /// Relay, but name no version on the timeline, as an older holder does.
    TimelineUnversioned,
}
#[derive(Default)]
struct Seen {
    prepares: AtomicUsize,
    fetches: AtomicUsize,
    last: Mutex<Option<NarrationPrepareRequest>>,
}
struct NarrationHolder {
    _dir: TempDir,
    node: Arc<Node>,
    answer: Arc<Mutex<Answer>>,
    seen: Arc<Seen>,
    task: JoinHandle<()>,
}
impl Drop for NarrationHolder {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl NarrationHolder {
    /// Joins with an identity that sorts before the server's, so the reader
    /// asks this holder first.
    async fn join(s: &Server) -> Self {
        let (dir, node) = loop {
            let dir = TempDir::new().unwrap();
            let node = Node::open(dir.path().join("node"), "Holder", Some(s.net.clone()))
                .await
                .unwrap();
            if node.id() < s.node.id() {
                break (dir, Arc::new(node));
            }
        };
        s.node.introduce(node.identity().await).await.unwrap();
        node.ask(s.node.id()).await.unwrap();
        let waiting = s.node.waiting().await.remove(0);
        s.node.admit(&waiting).await.unwrap();
        timeout(Duration::from_secs(6), async {
            while node.join_state().await != reader_node::JoinState::Joined {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let answer = Arc::new(Mutex::new(Answer::Relay));
        let seen = Arc::new(Seen::default());
        let task = serve(node.clone(), s.state.clone(), answer.clone(), seen.clone());
        // Until the server's pass classifies the holder, the server holds
        // every title back from members, so its own answers are pending and
        // a test that needs the server to win a race would fail by chance.
        let identity = s.state.positions.identity().unwrap();
        timeout(Duration::from_secs(6), async {
            while !identity.trusted(&node.id()) {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the server classifies the holder");
        Self {
            _dir: dir,
            node,
            answer,
            seen,
            task,
        }
    }
    fn set(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }
    fn prepares(&self) -> usize {
        self.seen.prepares.load(Ordering::SeqCst)
    }
    fn fetches(&self) -> usize {
        self.seen.fetches.load(Ordering::SeqCst)
    }
}
fn serve(
    node: Arc<Node>,
    state: Arc<AppState>,
    answer: Arc<Mutex<Answer>>,
    seen: Arc<Seen>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok(request) = node.accept().await {
            let (state, answer, seen) = (state.clone(), answer.clone(), seen.clone());
            tokio::spawn(async move {
                let mut stream = request.stream;
                let Ok(n) = stream.recv.read_u32().await else {
                    return;
                };
                let mut body = vec![0; n as usize];
                if stream.recv.read_exact(&mut body).await.is_err() {
                    return;
                }
                let how = *answer.lock().unwrap();
                let reply = match request.channel {
                    Channel::Rpc => rpc(&state, how, &seen, &body).await,
                    Channel::Content => content(&state, how, &seen, &body),
                    Channel::Records | Channel::Upload => return,
                };
                let Some(reply) = reply else {
                    return std::future::pending().await;
                };
                let _ = stream.send.write_all(&reply).await;
                let _ = stream.send.shutdown().await;
            });
        }
    })
}
async fn rpc(state: &Arc<AppState>, how: Answer, seen: &Seen, body: &[u8]) -> Option<Vec<u8>> {
    let request: RpcRequest = serde_json::from_slice(body).unwrap();
    let response = match request {
        RpcRequest::NarrationTimeline(_) if how == Answer::SilentTimeline => return None,
        RpcRequest::NarrationPrepare(ref q) => {
            seen.prepares.fetch_add(1, Ordering::SeqCst);
            *seen.last.lock().unwrap() = Some(q.clone());
            let state = state.clone();
            let real = tokio::task::spawn_blocking(move || {
                comics_server::rpc::dispatch::dispatch(&state, request)
            })
            .await
            .unwrap();
            prepared(real, how)
        }
        RpcRequest::NarrationTimeline(_) => {
            let mut response = comics_server::rpc::dispatch::dispatch(state, request);
            if let RpcResponse::NarrationTimeline(NarrationTimelineOutcome::Ready(t)) =
                &mut response
            {
                match how {
                    Answer::TimelineOtherVersion => {
                        t.version = Some("d1-ffffffffffffffffffffffffffffffff".into())
                    }
                    Answer::TimelineUnversioned => t.version = None,
                    _ => {}
                }
            }
            response
        }
        // A narration holder offers nothing else.
        _ => return None,
    };
    let data = serde_json::to_vec(&response).unwrap();
    let mut reply = (data.len() as u32).to_be_bytes().to_vec();
    reply.extend(data);
    Some(reply)
}
fn prepared(mut response: RpcResponse, how: Answer) -> RpcResponse {
    let RpcResponse::NarrationPrepare(outcome) = &mut response else {
        return response;
    };
    match how {
        Answer::Stale => {
            *outcome = NarrationPrepareOutcome::StaleGeneration(RpcStalePublicationGeneration {
                current_generation: "newer".into(),
                base_revision: RpcRevision(0),
            })
        }
        Answer::OtherVersion => {
            if let NarrationPrepareOutcome::Ready(batch) = outcome {
                if let Some(w) = &mut batch.window {
                    let other = format!("d1-{}", "f".repeat(32));
                    let mut parts: Vec<String> =
                        w.audio_url.split('/').map(str::to_owned).collect();
                    // ["", "narration", book, version, "windows", id, "audio.wav"]
                    parts[3] = other;
                    w.audio_url = parts.join("/");
                }
            }
        }
        Answer::Queued | Answer::Elsewhere => {
            if let NarrationPrepareOutcome::Ready(batch) = outcome {
                if how == Answer::Queued {
                    batch.window = None;
                    for s in &mut batch.segments {
                        s.state = RpcNarrationSegmentState::Queued(RpcNarrationRetry {
                            retry_after_ms: 100,
                        });
                    }
                } else if let Some(w) = &mut batch.window {
                    w.audio_url = w.audio_url.replace("/windows/", "/");
                }
            }
        }
        _ => {}
    }
    response
}
fn content(state: &AppState, how: Answer, seen: &Seen, body: &[u8]) -> Option<Vec<u8>> {
    let url = std::str::from_utf8(body).unwrap();
    // The holder holds no library of its own: it says so, as a reader does,
    // so the server can classify it and does not hold its titles back.
    if url == MIRROR_ROLE_PATH {
        let mut reply = 200u16.to_be_bytes().to_vec();
        reply.extend((READER_ROLE.len() as u64).to_be_bytes());
        reply.extend(READER_ROLE);
        return Some(reply);
    }
    let parts: Vec<_> = url.trim_start_matches('/').split('/').collect();
    // Count narration audio only: the reader may ask a member for other
    // content (a publication's resources), which this holder never serves.
    let ["narration", book, version, "windows", id, "audio.wav"] = parts[..] else {
        return Some([404u16.to_be_bytes().as_slice(), &0u64.to_be_bytes()].concat());
    };
    seen.fetches.fetch_add(1, Ordering::SeqCst);
    let (_, path) = load_window(&state.cache_root, book, version, id).unwrap();
    let mut bytes = fs::read(path).unwrap();
    match how {
        Answer::Corrupt => *bytes.last_mut().unwrap() ^= 1,
        Answer::Short => {
            bytes.pop();
        }
        _ => {}
    }
    let mut reply = 200u16.to_be_bytes().to_vec();
    reply.extend((bytes.len() as u64).to_be_bytes());
    reply.extend(bytes);
    Some(reply)
}

/// A joined reader and the book's ID and only chapter key.
async fn reader_with_book(s: &Server, dir: &TempDir) -> (LiveLibrary, NodeId, String, String) {
    support::add_book_with(&s.state, CHAPTER);
    let (l, id) = s.pair(dir, "Phone").await;
    let book = ready(l.catalog())
        .await
        .items
        .into_iter()
        .find(|i| matches!(i.kind, Kind::Book { .. }))
        .unwrap()
        .id;
    let key = ready(l.contents(&book, &seen(l.catalog(), &book).await))
        .await
        .remove(0)
        .key;
    (l, id, book, key)
}
/// Every content file the device stores for items.
fn stored(dir: &TempDir) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir.path()).unwrap() {
        let item = item.unwrap();
        if item.file_name().to_string_lossy().starts_with("item-") {
            files.extend(
                fs::read_dir(item.path())
                    .unwrap()
                    .map(|f| f.unwrap().path()),
            );
        }
    }
    files.sort();
    files
}
/// Windows sit under the publication's derivative version, not its
/// generation.
fn window_bytes(s: &Server, book: &str) -> Vec<Vec<u8>> {
    let version = s
        .state
        .catalog
        .prose_publication(book)
        .unwrap()
        .unwrap()
        .version;
    let windows = s
        .state
        .cache_root
        .join("narration")
        .join(book)
        .join(&version)
        .join("windows");
    let Ok(entries) = fs::read_dir(windows) else {
        return Vec::new();
    };
    entries
        .map(|e| fs::read(e.unwrap().path().join("audio.wav")).unwrap())
        .collect()
}

#[tokio::test]
async fn narration_starts_at_the_chapters_first_sentence_with_the_servers_window() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let before = stored(&dir);
    let n = ready(l.narration(&book, &opened, &key, None)).await;
    assert_eq!(
        (n.book.as_str(), n.chapter.as_str()),
        (book.as_str(), key.as_str())
    );
    let text: Vec<_> = n.sentences.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(text, ["Chapter One", "The first sentence is short."]);
    // Two 10 ms sentences, no pause between them.
    assert_eq!(
        n.sentences
            .iter()
            .map(|s| (s.start_ms, s.duration_ms))
            .collect::<Vec<_>>(),
        [(0, 10), (10, 10)]
    );
    assert_eq!(n.duration_ms, 20);
    assert_eq!(window_bytes(&s, &book), [n.audio.to_vec()]);
    // Nothing is kept on the device and no place is saved.
    assert_eq!(stored(&dir), before);
    assert_eq!(ready(l.progress(&book, &opened)).await, Progress::Unread);
    assert!(s.state.positions.book_position(&book).unwrap().is_none());
    assert_eq!(
        answer(l.narration("a", &seen(l.catalog(), "a").await, "one.xhtml", None)).await,
        Err(Failure::NotFound)
    );
    assert_eq!(
        answer(l.narration(&book, &opened, "two.xhtml", None)).await,
        Err(Failure::NotFound)
    );
}

#[tokio::test]
async fn prepare_and_audio_go_only_to_the_holder_that_answered_the_timeline() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    // The holder answers first, so it narrates.
    let n = ready(l.narration(&book, &opened, &key, None)).await;
    assert_eq!(window_bytes(&s, &book), [n.audio.to_vec()]);
    assert!(holder.prepares() >= 1);
    assert_eq!(holder.fetches(), 1);
    let asked = holder.seen.last.lock().unwrap().clone().unwrap();
    assert_eq!(asked.max_segments, 2);
    assert_eq!(asked.sentence_pause_ms, 0);
    assert!(matches!(asked.voice, RpcNarrationVoice::AfBella));
    assert_eq!(asked.resource, key);
    // A holder whose timeline stalls is never asked to prepare or serve.
    holder.set(Answer::SilentTimeline);
    let (prepares, fetches) = (holder.prepares(), holder.fetches());
    let n = ready(l.narration(&book, &opened, &key, None)).await;
    assert_eq!(n.sentences.len(), 2);
    assert_eq!((holder.prepares(), holder.fetches()), (prepares, fetches));
}

#[tokio::test]
async fn audio_that_does_not_check_out_fails_without_another_holder() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    for (how, fetched) in [
        (Answer::Corrupt, 1),
        (Answer::Short, 1),
        (Answer::Elsewhere, 0),
        (Answer::OtherVersion, 0),
        (Answer::Stale, 0),
    ] {
        holder.set(how);
        let fetches = holder.fetches();
        // The server holds good audio, but only the narrating holder is asked.
        assert_eq!(
            answer(l.narration(&book, &opened, &key, None)).await,
            Err(Failure::Unavailable),
            "{how:?}"
        );
        assert_eq!(holder.fetches(), fetches + fetched, "{how:?}");
    }
    assert_eq!(ready(l.progress(&book, &opened)).await, Progress::Unread);
}

#[tokio::test]
async fn dropping_the_reply_stops_asking_the_holder() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    holder.set(Answer::Queued);
    let reply = l.narration(&book, &opened, &key, None);
    timeout(Duration::from_secs(5), async {
        while holder.prepares() < 3 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(reply.poll(), State::Loading));
    drop(reply);
    // One prepare may already be on its way.
    sleep(Duration::from_millis(300)).await;
    let after = holder.prepares();
    sleep(Duration::from_millis(600)).await;
    assert_eq!(holder.prepares(), after);
    assert_eq!(holder.fetches(), 0);
    // Other reads are not held up meanwhile.
    holder.set(Answer::Relay);
    assert_eq!(
        ready(l.narration(&book, &opened, &key, None))
            .await
            .sentences
            .len(),
        2
    );
}

#[tokio::test]
async fn a_quarantined_book_is_never_narrated() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    assert_eq!(
        ready(l.narration(&book, &opened, &key, None))
            .await
            .sentences
            .len(),
        2
    );
    ready(l.quarantine([book.clone()])).await;
    let (prepares, fetches) = (holder.prepares(), holder.fetches());
    assert_eq!(
        answer(l.narration(&book, &opened, &key, None)).await,
        Err(Failure::Unavailable)
    );
    assert_eq!((holder.prepares(), holder.fetches()), (prepares, fetches));
}

#[tokio::test]
async fn the_narration_names_the_exact_content_it_is_for() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let publication = s.state.catalog.prose_publication(&book).unwrap().unwrap();
    assert_ne!(publication.version, publication.generation);
    let n = ready(l.narration(&book, &opened, &key, None)).await;
    assert_eq!(n.version, publication.version);
}

/// Replace the book's EPUB with other bytes of the same length and put its
/// modification time back, as a same-size same-mtime substitution does:
/// the generation stays, the content version changes.
fn substitute_same_generation(s: &Server, book: &str) -> (String, String) {
    let before = s.state.catalog.prose_publication(book).unwrap().unwrap();
    let path = s.state.cache_root.join("novels").join("generated.epub");
    let len = fs::metadata(&path).unwrap().len();
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    support::add_book_with(&s.state, &CHAPTER.replace("short", "brief"));
    assert_eq!(fs::metadata(&path).unwrap().len(), len);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    comics_server::library::Library::new(
        s.state.cache_root.join("novels"),
        s.state.cache_root.clone(),
        Default::default(),
        s.state.catalog.clone(),
        s.state.positions.clone(),
    )
    .refresh()
    .unwrap();
    let after = s.state.catalog.prose_publication(book).unwrap().unwrap();
    assert_eq!(after.generation, before.generation, "the generation stays");
    assert_ne!(after.version, before.version, "the content version changes");
    (before.version, after.version)
}

#[tokio::test]
async fn a_same_generation_substitution_during_prepare_never_returns_old_bytes() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    // The holder answers first and keeps the prepare waiting.
    holder.set(Answer::Queued);
    let reply = l.narration(&book, &opened, &key, None);
    timeout(Duration::from_secs(5), async {
        while holder.prepares() < 1 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (old, new) = substitute_same_generation(&s, &book);
    holder.set(Answer::Relay);
    // The window that comes now is for the new bytes, under the same
    // generation: the request asked about the old ones, so it fails.
    let failed = timeout(Duration::from_secs(8), async {
        loop {
            match reply.poll() {
                State::Loading => sleep(Duration::from_millis(10)).await,
                State::Ready(n) => return Ok(n),
                State::Failed(f) => return Err(f),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(failed.map(|n| n.version), Err(Failure::Unavailable));
    // Once the device lists the new version, narration is of the new bytes.
    let n = timeout(Duration::from_secs(10), async {
        loop {
            // The reader opens what the device lists now.
            let now = content_in(&ready(l.catalog()).await, &book);
            if let Ok(n) = answer(l.narration(&book, &now, &key, None)).await {
                return n;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("narration of the new version");
    assert_eq!(n.version, new);
    assert_ne!(n.version, old);
    let text: Vec<_> = n.sentences.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(text, ["Chapter One", "The first sentence is brief."]);
    assert!(window_bytes(&s, &book).contains(&n.audio.to_vec()));
}

#[tokio::test]
async fn a_timeline_without_the_listed_version_yields_to_the_next_holder() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, phone, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    for how in [Answer::TimelineOtherVersion, Answer::TimelineUnversioned] {
        holder.set(how);
        let (prepares, fetches) = (holder.prepares(), holder.fetches());
        // The holder answers first with the same generation; the server,
        // which names the listed version, narrates instead.
        let n = answer(l.narration(&book, &opened, &key, None))
            .await
            .unwrap_or_else(|e| panic!("{how:?}: {e:?}"));
        assert!(
            window_bytes(&s, &book).contains(&n.audio.to_vec()),
            "{how:?}"
        );
        assert_eq!(
            (holder.prepares(), holder.fetches()),
            (prepares, fetches),
            "{how:?}: the holder is never asked to prepare or serve"
        );
    }
    // With only that holder left, nothing is narrated.
    s.cut(&l, phone).await;
    holder.set(Answer::TimelineOtherVersion);
    let prepares = holder.prepares();
    assert!(answer(l.narration(&book, &opened, &key, None))
        .await
        .is_err());
    assert_eq!(holder.prepares(), prepares);
}

#[tokio::test]
async fn playing_audio_stops_being_current_on_a_revision_or_a_quarantine() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, phone, book, key) = reader_with_book(&s, &dir).await;
    // The edition the reader opened, as it keeps it.
    let opened = seen(l.catalog(), &book).await;
    let n = ready(l.narration(&book, &opened, &key, None)).await;
    assert!(ready(l.narration_current(&book, &opened, &n.version)).await);
    let other = "d1-fedcba9876543210fedcba9876543210";
    assert!(!ready(l.narration_current(&book, &opened, other)).await);
    assert!(
        !ready(l.narration_current("a", "", &n.version)).await,
        "a comic"
    );
    // A same-generation substitution the device has not read yet: the
    // library that holds the book says the old audio is not current.
    let (old, new) = substitute_same_generation(&s, &book);
    assert_eq!(old, n.version);
    assert!(!ready(l.narration_current(&book, &opened, &old)).await);
    assert!(
        !ready(l.narration_current(&book, &opened, &new)).await,
        "not listed yet"
    );
    // A reader that holds no library answer keeps its own listing.
    let holder = NarrationHolder::join(&s).await;
    link(&l, holder.node.id(), true).await;
    s.cut(&l, phone).await;
    assert!(ready(l.narration_current(&book, &opened, &old)).await);
    // A quarantine ends it whatever the listing says.
    ready(l.quarantine([book.clone()])).await;
    assert!(!ready(l.narration_current(&book, &opened, &old)).await);
}

/// The book was opened in one edition and is replaced by a same-generation
/// substitution: narration is not prepared for the opened edition, and
/// audio of it is no longer current.
#[tokio::test]
async fn narration_is_only_for_the_opened_edition() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, _, book, key) = reader_with_book(&s, &dir).await;
    let opened = seen(l.catalog(), &book).await;
    let n = ready(l.narration(&book, &opened, &key, None)).await;
    assert!(ready(l.narration_current(&book, &opened, &n.version)).await);
    substitute_same_generation(&s, &book);
    let now = seen(l.catalog(), &book).await;
    assert_ne!(now, opened);
    assert_eq!(
        answer(l.narration(&book, &opened, &key, None)).await,
        Err(Failure::NotFound)
    );
    assert!(!ready(l.narration_current(&book, &opened, &n.version)).await);
}
