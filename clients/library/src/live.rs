mod add;
mod binding;
mod cache;
mod holders;
mod join;
mod migrate;
mod narration;
mod peers;
mod wire;
use reader_node::{InMemoryNetwork, Node, NodeId};
use std::rc::Rc;
mod places;
mod progress;
mod quarantine;
mod records;

use crate::*;
use comics_rpc::*;
use records::Records;
use std::{
    cell::RefCell,
    fs,
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    pin::Pin,
    thread,
    time::Duration,
};
use tokio::sync::mpsc;

pub const DEFAULT_SERVER: &str = "http://127.0.0.1:4288";
type Result<T> = std::result::Result<T, Failure>;
type Job = Box<dyn for<'a> FnOnce(&'a Device) -> Pin<Box<dyn Future<Output = ()> + 'a>> + Send>;
/// Work that runs beside both queues, for as long as its caller waits.
type Detached = Box<dyn FnOnce(Rc<Device>) -> Pin<Box<dyn Future<Output = ()>>> + Send>;

/// Open one instance per directory (one directory per server). No caller runtime required.
pub struct LiveLibrary {
    local: Option<mpsc::UnboundedSender<Job>>,
    detached: mpsc::UnboundedSender<Detached>,
    worker: Option<thread::JoinHandle<()>>,
}
struct Device {
    root: PathBuf,
    server: String,
    node: Node,
    joining: RefCell<JoinState>,
    limit: u64,
    records: RefCell<Records>,
    quarantine: RefCell<std::collections::BTreeSet<String>>,
    marked: RefCell<std::collections::BTreeSet<String>>,
    downloads: mpsc::UnboundedSender<Job>,
}
#[derive(Debug, PartialEq)]
pub enum OpenError {
    StoreInUse,
    Unavailable,
}
impl From<Failure> for OpenError {
    fn from(_: Failure) -> Self {
        Self::Unavailable
    }
}
type OpenResult<T> = std::result::Result<T, OpenError>;
pub struct LiveConfig {
    /// Explicit correction. None uses the hostname only on first creation.
    pub name: Option<String>,
    pub cache_bytes: u64,
    pub network: Option<InMemoryNetwork>,
}
impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            name: None,
            cache_bytes: 256 * 1024 * 1024,
            network: None,
        }
    }
}
impl LiveLibrary {
    pub fn new(server: impl Into<String>, directory: impl AsRef<Path>) -> OpenResult<Self> {
        Self::open(server, directory, LiveConfig::default())
    }
    pub fn with_cache_limit(
        server: impl Into<String>,
        directory: impl AsRef<Path>,
        limit: u64,
    ) -> OpenResult<Self> {
        Self::open(
            server,
            directory,
            LiveConfig {
                cache_bytes: limit,
                ..Default::default()
            },
        )
    }
    pub fn open(
        server: impl Into<String>,
        directory: impl AsRef<Path>,
        config: LiveConfig,
    ) -> OpenResult<Self> {
        let server = server.into().trim_end_matches('/').to_owned();
        let root = directory.as_ref().to_owned();
        let (tx, local) = mpsc::unbounded_channel::<Job>();
        let (detached, aside) = mpsc::unbounded_channel::<Detached>();
        let (ready, init) = std::sync::mpsc::channel();
        let worker = thread::Builder::new()
            .name("reader-library".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                let run = Device::run(server, root, config, local, aside, ready);
                tokio::task::LocalSet::new().block_on(&rt, run);
            })
            .map_err(unavailable)?;
        if let Err(error) = init.recv().unwrap_or(Err(OpenError::Unavailable)) {
            // Wait for all worker tasks to release the directory before retry.
            let _ = worker.join();
            return Err(error);
        }
        Ok(Self {
            local: Some(tx),
            detached,
            worker: Some(worker),
        })
    }
    /// Containment seam for R41, outside the `Library` trait: mark bare IDs
    /// known to name different books on different members. Ready carries
    /// the whole set after it is committed to disk; it survives restart.
    /// Queued behind earlier local writes, so a save submitted before this
    /// call may still land.
    pub fn quarantine(&self, ids: impl IntoIterator<Item = String>) -> Reply<Vec<String>> {
        let ids: Vec<String> = ids.into_iter().collect();
        self.local(async move |d| d.add_quarantine(ids))
    }
    /// Runs `f` once joined, beside both queues, until it answers or the
    /// caller drops the Reply. Dropping stops it at once and resets its streams.
    fn aside<T: Send + 'static>(
        &self,
        f: impl AsyncFnOnce(&Device) -> Result<T> + Send + 'static,
    ) -> Reply<T> {
        let (tx, watch, r) = Reply::watched();
        let _ = self.detached.send(Box::new(move |d| {
            Box::pin(async move {
                let work = async {
                    match d.joined().await {
                        Ok(()) => f(&*d).await,
                        Err(e) => Err(e),
                    }
                };
                let dropped = async {
                    while !watch.dropped() {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                };
                tokio::select! {
                    result = work => { let _ = tx.send(result); }
                    () = dropped => {}
                }
            })
        }));
        r
    }
    fn local<T: Send + 'static>(
        &self,
        f: impl AsyncFnOnce(&Device) -> Result<T> + Send + 'static,
    ) -> Reply<T> {
        let (tx, r) = Reply::channel();
        let _ = self.local.as_ref().unwrap().send(Box::new(move |d| {
            Box::pin(async move {
                let _ = tx.send(f(d).await);
            })
        }));
        r
    }
    fn download<T: Send + 'static>(
        &self,
        f: impl AsyncFnOnce(&Device) -> Result<T> + Send + 'static,
    ) -> Reply<T> {
        let (tx, r) = Reply::channel();
        let _ = self.local.as_ref().unwrap().send(Box::new(move |device| {
            Box::pin(async move {
                let _ = device.downloads.send(Box::new(move |d| {
                    Box::pin(async move {
                        let _ = tx.send(match d.joined().await {
                            Ok(()) => f(d).await,
                            Err(e) => Err(e),
                        });
                    })
                }));
            })
        }));
        r
    }
}
impl Device {
    // FIFO for local writes and observations, separate FIFO for downloads.
    // Remote streams and record sync continue while either queue is busy.
    async fn run(
        server: String,
        root: PathBuf,
        config: LiveConfig,
        mut local: mpsc::UnboundedReceiver<Job>,
        mut aside: mpsc::UnboundedReceiver<Detached>,
        ready: std::sync::mpsc::Sender<OpenResult<()>>,
    ) {
        let (downloads, mut queue) = mpsc::unbounded_channel::<Job>();
        let name = config.name.clone();
        let d = match Self::open(server, root, config, downloads).await {
            Ok(d) => d,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        let pending_name = if d.node.asking().await.is_some() {
            name
        } else {
            if let Some(name) = name {
                if let Err(error) = d.apply_name(&name).await {
                    let _ = ready.send(Err(error.into()));
                    return;
                }
            }
            None
        };
        let device = Rc::new(d);
        if ready.send(Ok(())).is_err() {
            return;
        }
        tokio::task::spawn_local(device.clone().introduce());
        tokio::select! {
            _ = async {while let Some(job) = local.recv().await { job(&device).await }} => {},
            _ = async {while let Some(job) = queue.recv().await { job(&device).await }} => {},
            _ = async {while let Some(job) = aside.recv().await { tokio::task::spawn_local(job(device.clone())); }} => {},
            _ = device.serve() => {},
            _ = device.observe(pending_name) => {},
        }
    }
    async fn open(
        server: String,
        root: PathBuf,
        config: LiveConfig,
        downloads: mpsc::UnboundedSender<Job>,
    ) -> OpenResult<Self> {
        let records = RefCell::new(Records::load(&root, &server)?);
        let quarantine = RefCell::new(quarantine::load(&root)?);
        let marked = RefCell::new(Default::default());
        let initial = config.name.unwrap_or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Reader".into())
        });
        let node = Node::open(root.join("node"), &initial, config.network)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::WouldBlock => OpenError::StoreInUse,
                _ => OpenError::Unavailable,
            })?;
        let d = Self {
            root,
            server,
            node,
            joining: RefCell::new(JoinState::NotAsked),
            limit: config.cache_bytes,
            records,
            quarantine,
            marked,
            downloads,
        };
        if d.joined().await.is_err() {
            d.records.borrow().check_introduction(&d.server)?;
        }
        // Before migration, which must not order a marked ID's old row.
        d.adopt_markers().await;
        d.migrate()?;
        d.evict()?;
        Ok(d)
    }
}
impl Drop for LiveLibrary {
    fn drop(&mut self) {
        self.local.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Library for LiveLibrary {
    fn devices(&self) -> Reply<Devices> {
        self.local(Device::devices)
    }
    fn rename(&self, name: &str) -> Reply<Devices> {
        let name = name.to_owned();
        self.local(async move |d| {
            d.node.rename(&name).await.map_err(unavailable)?;
            d.devices().await
        })
    }
    fn admit(&self, id: &str) -> Reply<Devices> {
        let id = id.to_owned();
        self.local(async move |d| d.change_member(&id, true).await)
    }
    fn remove(&self, id: &str) -> Reply<Devices> {
        let id = id.to_owned();
        self.local(async move |d| d.change_member(&id, false).await)
    }
    fn content_place(&self, id: &str) -> Reply<ContentPlace> {
        let id = id.to_owned();
        self.download(async move |d| d.content_place(&id).await)
    }
    fn catalog(&self) -> Reply<Catalog> {
        self.download(Device::catalog)
    }
    fn manifest(&self, id: &str, content: &str) -> Reply<Vec<Page>> {
        let (id, content) = (id.to_owned(), content.to_owned());
        self.download(async move |d| {
            Ok(d.pages(&id, &content, true)
                .await?
                .into_iter()
                .map(Page::from)
                .collect())
        })
    }
    fn page(&self, id: &str, content: &str, number: u32) -> Reply<Artwork> {
        let (id, content) = (id.to_owned(), content.to_owned());
        self.download(async move |d| d.page(&id, &content, number).await)
    }
    fn contents(&self, id: &str, content: &str) -> Reply<Vec<Chapter>> {
        let (id, content) = (id.to_owned(), content.to_owned());
        self.download(async move |d| d.contents(&id, &content).await)
    }
    fn chapter(&self, id: &str, content: &str, key: &str) -> Reply<ChapterText> {
        let (id, content, key) = (id.to_owned(), content.to_owned(), key.to_owned());
        self.download(async move |d| d.chapter(&id, &content, &key).await)
    }
    fn narration(
        &self,
        id: &str,
        content: &str,
        chapter: &str,
        from: Option<TextPoint>,
    ) -> Reply<Narration> {
        let (id, content, chapter) = (id.to_owned(), content.to_owned(), chapter.to_owned());
        self.aside(async move |d| d.narration(&id, &content, &chapter, from).await)
    }
    fn narration_current(&self, id: &str, content: &str, version: &str) -> Reply<bool> {
        let (id, content, version) = (id.to_owned(), content.to_owned(), version.to_owned());
        self.aside(async move |d| d.narration_current(&id, &content, &version).await)
    }
    fn keep(&self, id: &str, enabled: bool) -> Reply<bool> {
        let id = id.to_owned();
        self.download(async move |d| d.keep(&id, enabled).await)
    }
    fn progress(&self, id: &str, content: &str) -> Reply<Progress> {
        let (id, content) = (id.to_owned(), content.to_owned());
        self.local(async move |d| d.progress(&id, &content).await)
    }
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress> {
        let (id, content) = (id.to_owned(), content.to_owned());
        self.local(async move |d| d.save(&id, &content, place).await)
    }
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        let (id, content) = (id.to_owned(), content.to_owned());
        self.local(async move |d| d.resolve(&id, &content, shown, choice).await)
    }
    fn preferences(&self) -> Reply<Preferences> {
        self.local(async |d| Ok(d.records.borrow().prefs))
    }
    fn set_preferences(&self, value: Preferences) -> Reply<Preferences> {
        self.local(async move |d| {
            d.update(|r| {
                r.prefs = value;
                Ok(value)
            })
        })
    }
    fn add(&self, path: &Path) -> Reply<Added> {
        let path = path.to_owned();
        self.aside(async move |d| d.add(&path).await)
    }
}
fn unavailable(_: impl std::fmt::Debug) -> Failure {
    Failure::Unavailable
}
fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = fs::File::create(&tmp).map_err(unavailable)?;
    file.write_all(data).map_err(unavailable)?;
    file.sync_all().map_err(unavailable)?;
    fs::rename(tmp, path).map_err(unavailable)
}
