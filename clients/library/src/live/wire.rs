//! One request per authenticated stream. No HTTP fallback for member traffic.
use super::*;
use reader_node::{Channel, Incoming, Stream};
use std::io;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

const REQUEST: u64 = 256 * 1024;
const RESPONSE: u64 = 128 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(20);
const CHUNK: u64 = 64 * 1024;
/// Fill the buffer as bytes arrive, not to the length a peer claims, and fail
/// a reply that ends early.
async fn read(s: &mut Stream, n: u64, max: u64) -> io::Result<Vec<u8>> {
    if n > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::with_capacity(n.min(CHUNK) as usize);
    (&mut s.recv).take(n).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 != n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}
async fn send(s: &mut Stream, bytes: &[u8]) -> io::Result<()> {
    s.send
        .write_u32(bytes.len().try_into().map_err(io::Error::other)?)
        .await?;
    s.send.write_all(bytes).await
}
async fn request(node: &Node, id: NodeId, ch: Channel, bytes: &[u8]) -> io::Result<Stream> {
    let mut s = node.stream(id, ch).await?;
    send(&mut s, bytes).await?;
    s.send.shutdown().await?;
    Ok(s)
}
pub(super) async fn rpc(node: &Node, id: NodeId, r: &RpcRequest) -> io::Result<RpcResponse> {
    timeout(DEADLINE, async {
        let mut s = request(node, id, Channel::Rpc, &serde_json::to_vec(r)?).await?;
        let n = s.recv.read_u32().await?;
        Ok(serde_json::from_slice(
            &read(&mut s, n.into(), RESPONSE).await?,
        )?)
    })
    .await?
}
/// How long a library may take to judge a file it has received whole.
const VERDICT: Duration = Duration::from_secs(600);
/// Send the file at `path` to library `id` and read its verdict. The
/// file's length must still be `request.size`.
pub(super) async fn upload(
    node: &Node,
    id: NodeId,
    path: &std::path::Path,
    request: &comics_rpc::upload::UploadRequest,
) -> io::Result<comics_rpc::upload::UploadOutcome> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut s = node.stream(id, Channel::Upload).await?;
    send(&mut s, &serde_json::to_vec(request)?).await?;
    let sent = tokio::io::copy(&mut (&mut file).take(request.size), &mut s.send).await?;
    if sent != request.size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    s.send.shutdown().await?;
    timeout(VERDICT, async {
        let n = s.recv.read_u32().await?;
        Ok(serde_json::from_slice(
            &read(&mut s, n.into(), REQUEST).await?,
        )?)
    })
    .await?
}
pub(super) async fn get(node: &Node, id: NodeId, url: &str) -> io::Result<Option<Vec<u8>>> {
    get_at_most(node, id, url, RESPONSE).await
}
/// A reply that claims more than `max` bytes fails before any is read.
pub(super) async fn get_at_most(
    node: &Node,
    id: NodeId,
    url: &str,
    max: u64,
) -> io::Result<Option<Vec<u8>>> {
    timeout(DEADLINE, async {
        let mut s = request(node, id, Channel::Content, url.as_bytes()).await?;
        if s.recv.read_u16().await? != 200 {
            return Ok(None);
        }
        let n = s.recv.read_u64().await?;
        Ok(Some(read(&mut s, n, max.min(RESPONSE)).await?))
    })
    .await?
}
async fn exchange(
    d: &Device,
    Incoming {
        mut stream,
        channel,
        ..
    }: Incoming,
) -> io::Result<()> {
    let n = stream.recv.read_u32().await?;
    let bytes = read(&mut stream, n.into(), REQUEST).await?;
    match channel {
        Channel::Rpc => {
            if let Some(answer) = d.offer_rpc(serde_json::from_slice(&bytes)?).await {
                send(&mut stream, &serde_json::to_vec(&answer)?).await?;
            }
        }
        Channel::Content => {
            let path = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
            // Say explicitly that this node holds no library, so a server
            // can tell a reader from an old server that answers 404.
            let data = if path == comics_rpc::MIRROR_ROLE_PATH {
                Some(comics_rpc::READER_ROLE.to_vec())
            } else {
                d.offer_bytes(path).await
            };
            stream
                .send
                .write_u16(if data.is_some() { 200 } else { 404 })
                .await?;
            let data = data.unwrap_or_default();
            stream.send.write_u64(data.len() as u64).await?;
            stream.send.write_all(&data).await?;
        }
        // A reader holds no library to add to.
        Channel::Records | Channel::Upload => return Ok(()),
    }
    stream.send.shutdown().await
}
impl Device {
    pub(super) async fn serve(self: &Rc<Self>) {
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
            Some(_)=tasks.join_next()=>{},
            Ok(incoming)=self.node.accept(), if tasks.len()<32=>{let d=self.clone();tasks.spawn_local(async move{let _=timeout(DEADLINE,exchange(&d,incoming)).await;});}
            }
        }
    }
}
