use crate::{clock::Clock, state::Response, NodeId};
use iroh::{
    endpoint::{presets, Connection},
    Endpoint, SecretKey,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

const PAIR: &[u8] = b"comics/pair/1";
const ALPN: &[u8] = b"comics/node/1";
/// Independent byte halves; frame your own requests and responses. Shutdown
/// send to signal EOF. A cut may give EOF mid-frame; check lengths.
pub struct Stream {
    pub send: Box<dyn AsyncWrite + Send + Unpin>,
    pub recv: Box<dyn AsyncRead + Send + Unpin>,
}
impl Stream {
    fn memory(s: tokio::io::DuplexStream) -> Self {
        let (r, w) = tokio::io::split(s);
        Self {
            send: Box::new(w),
            recv: Box::new(r),
        }
    }
}
#[derive(Clone, Copy, Default)]
pub struct NetworkConfig {
    /// Applied before connecting and before opening each stream.
    pub delay: Duration,
}
#[derive(Clone)]
pub struct InMemoryNetwork {
    config: NetworkConfig,
    pub(crate) lifetime: u64,
    pub(crate) clock: Clock,
    inner: Arc<Mutex<Registry>>,
}
type Pair = (NodeId, NodeId);
type Incoming = mpsc::Sender<(NodeId, Link, bool)>;
#[derive(Default)]
struct Registry {
    nodes: BTreeMap<NodeId, Incoming>,
    cut: BTreeSet<Pair>,
    links: BTreeMap<Pair, CancellationToken>,
}
impl InMemoryNetwork {
    pub fn new(config: NetworkConfig) -> Self {
        Self {
            config,
            lifetime: 600,
            clock: Clock::default(),
            inner: Default::default(),
        }
    }
    /// Override the pairing lifetime for nodes opened with this handle.
    /// Resolution is seconds. Clones share links but can use different limits.
    pub fn with_pairing_lifetime(mut self, duration: Duration) -> Self {
        self.lifetime = duration.as_secs().clamp(1, 600);
        self
    }
    /// Move the clock of every node on this network forward, so pairing
    /// deadlines pass without waiting. All clones share one clock, whatever
    /// their pairing lifetime. Resolution is seconds.
    pub fn advance_clock(&self, by: Duration) {
        self.clock.advance(by.as_secs());
    }
    /// Symmetric partition. Interrupt existing streams as well as future dials.
    pub fn cut(&self, a: NodeId, b: NodeId) {
        let mut r = self.inner.lock().unwrap();
        let pair = (a.min(b), a.max(b));
        r.cut.insert(pair);
        for key in [(a, b), (b, a)] {
            if let Some(token) = r.links.remove(&key) {
                token.cancel()
            }
        }
    }
    /// Sessions return automatically; await Node::connect before using them.
    pub fn restore(&self, a: NodeId, b: NodeId) {
        self.inner.lock().unwrap().cut.remove(&(a.min(b), a.max(b)));
    }
    async fn dial(&self, a: NodeId, b: NodeId, pairing: bool) -> io::Result<Link> {
        tokio::time::sleep(self.config.delay).await;
        let mut r = self.inner.lock().unwrap();
        if r.cut.contains(&(a.min(b), a.max(b))) {
            return Err(offline());
        }
        let stop = CancellationToken::new();
        let code = Arc::new(AtomicU32::new(0));
        let (atx, arx) = mpsc::channel(64);
        let (btx, brx) = mpsc::channel(64);
        let make = |tx, rx| Link::Memory {
            code: code.clone(),
            tx,
            rx: tokio::sync::Mutex::new(rx),
            stop: stop.clone(),
            delay: self.config.delay,
        };
        r.nodes
            .get(&b)
            .ok_or_else(offline)?
            .try_send((a, make(atx, brx), pairing))
            .map_err(|_| offline())?;
        r.links.insert((a, b), stop.clone());
        Ok(make(btx, arx))
    }
}
pub(crate) fn offline() -> io::Error {
    io::ErrorKind::NotConnected.into()
}
#[derive(Clone)]
pub(crate) enum Network {
    Real(Endpoint),
    Memory(InMemoryNetwork),
}
impl Network {
    pub async fn bind(
        key: SecretKey,
        memory: Option<InMemoryNetwork>,
        tx: Incoming,
        stop: CancellationToken,
    ) -> io::Result<Self> {
        if let Some(net) = memory {
            net.inner.lock().unwrap().nodes.insert(key.public(), tx);
            return Ok(Self::Memory(net));
        }
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(key)
            .alpns(vec![ALPN.to_vec(), PAIR.to_vec()])
            .bind()
            .await
            .map_err(io::Error::other)?;
        let listener = endpoint.clone();
        tokio::spawn(async move {
            while let Some(incoming) = stop.run_until_cancelled(listener.accept()).await.flatten() {
                // Count unauthenticated handshakes against the bounded inbox.
                let Ok(slot) = tx.clone().try_reserve_owned() else {
                    continue;
                };
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        let pairing = conn.alpn() == PAIR;
                        slot.send((conn.remote_id(), Link::Real(conn), pairing));
                    }
                });
            }
            listener.close().await;
        });
        Ok(Self::Real(endpoint))
    }
    pub async fn dial(&self, a: NodeId, b: NodeId, pairing: bool) -> io::Result<Link> {
        match self {
            Self::Real(e) => e
                .connect(b, if pairing { PAIR } else { ALPN })
                .await
                .map(Link::Real)
                .map_err(io::Error::other),
            Self::Memory(m) => m.dial(a, b, pairing).await,
        }
    }
}
pub(crate) enum Link {
    Real(Connection),
    Memory {
        code: Arc<AtomicU32>,
        tx: mpsc::Sender<Stream>,
        rx: tokio::sync::Mutex<mpsc::Receiver<Stream>>,
        stop: CancellationToken,
        delay: Duration,
    },
}
// Authenticated QUIC close reasons only: no application stream, membership
// record, or other group data crosses the non-member boundary.
const WAITING: u32 = 0x5101;
const REFUSED: u32 = 0x5102;
const MISSING: u32 = 0x5103;
impl Link {
    pub fn reject(&self, status: Response) {
        let value = match status {
            Response::Waiting => WAITING,
            Response::Refused => REFUSED,
            Response::Missing => MISSING,
        };
        match self {
            Self::Real(c) => c.close(value.into(), b""),
            Self::Memory { code, stop, .. } => {
                code.store(value, Ordering::Release);
                stop.cancel()
            }
        }
    }
    pub fn response(&self) -> Option<Response> {
        let value = match self {
            Self::Real(c) => match c.close_reason()? {
                iroh::endpoint::ConnectionError::ApplicationClosed(reason) => {
                    u32::try_from(reason.error_code.into_inner()).ok()?
                }
                _ => return None,
            },
            Self::Memory { code, .. } => code.load(Ordering::Acquire),
        };
        match value {
            WAITING => Some(Response::Waiting),
            REFUSED => Some(Response::Refused),
            MISSING => Some(Response::Missing),
            _ => None,
        }
    }

    pub async fn closed(&self) {
        match self {
            Self::Real(c) => {
                c.closed().await;
            }
            Self::Memory { stop, .. } => stop.cancelled().await,
        }
    }
    pub fn close(&self) {
        match self {
            Self::Real(c) => c.close(0u32.into(), b"closed"),
            Self::Memory { stop, .. } => stop.cancel(),
        }
    }
    pub async fn stream(&self, open: bool) -> io::Result<Stream> {
        match self {
            Self::Real(c) => {
                let (send, recv) = if open {
                    c.open_bi().await.map_err(io::Error::other)?
                } else {
                    c.accept_bi().await.map_err(io::Error::other)?
                };
                Ok(Stream {
                    send: Box::new(send),
                    recv: Box::new(recv),
                })
            }
            Self::Memory {
                tx,
                rx,
                stop,
                delay,
                ..
            } => stop
                .run_until_cancelled(async {
                    if !open {
                        return rx.lock().await.recv().await.ok_or_else(offline);
                    }
                    tokio::time::sleep(*delay).await;
                    let (a, mut left) = tokio::io::duplex(8192);
                    let (b, mut right) = tokio::io::duplex(8192);
                    let cancel = stop.clone();
                    tokio::spawn(async move {
                        let _ = cancel
                            .run_until_cancelled(tokio::io::copy_bidirectional(
                                &mut left, &mut right,
                            ))
                            .await;
                    });
                    tx.send(Stream::memory(b)).await.map_err(|_| offline())?;
                    Ok(Stream::memory(a))
                })
                .await
                .ok_or_else(offline)?,
        }
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.close()
    }
}
