use crate::{
    records::{covers, Key, Record, Version},
    state::{denied, invalid, Event, Store},
    NodeId, Stream,
};
use serde::{de::DeserializeOwned, Serialize};
use std::{collections::BTreeMap, io, sync::atomic::Ordering};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::Mutex,
};

type Summary = Vec<(Key, Version)>;
type Known = BTreeMap<Key, Vec<Version>>;
const MAX_FRAME: usize = 64 * 1024 * 1024;
async fn send(w: &mut (dyn AsyncWrite + Send + Unpin), value: &impl Serialize) -> io::Result<()> {
    let buf = serde_json::to_vec(value)?;
    if buf.len() > MAX_FRAME {
        return Err(invalid());
    }
    w.write_u32(buf.len() as u32).await?;
    w.write_all(&buf).await
}
async fn receive<T: DeserializeOwned>(r: &mut (dyn AsyncRead + Send + Unpin)) -> io::Result<T> {
    let n = r.read_u32().await? as usize;
    if n > MAX_FRAME {
        return Err(invalid());
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}
// Peer knowledge belongs to this connection only. On error or lag, start
// again with the peer's durable heads, never a speculative send cursor.
fn note(known: &mut Known, key: Key, version: Version) -> bool {
    let heads = known.entry(key).or_default();
    if heads.iter().any(|v| covers(v, &version)) {
        return false;
    }
    heads.retain(|v| !covers(&version, v));
    heads.push(version);
    true
}
pub(crate) async fn sync(store: &Store, peer: NodeId, mut stream: Stream) -> io::Result<()> {
    let mut updates = store.events.subscribe();
    let snapshot = store.data.lock().await.records.clone();
    let summary: Summary = snapshot
        .all()
        .iter()
        .map(|r| (r.key.clone(), r.version.clone()))
        .collect();
    let (_, other) = tokio::try_join!(
        send(&mut *stream.send, &summary),
        receive::<Summary>(&mut *stream.recv)
    )?;
    let mut known = Known::new();
    for (key, v) in other {
        note(&mut known, key, v);
    }
    let known = Mutex::new(known);
    let push = async {
        let mut batch = snapshot.all().to_vec();
        loop {
            for record in batch.drain(..) {
                if note(
                    &mut *known.lock().await,
                    record.key.clone(),
                    record.version.clone(),
                ) {
                    send(&mut *stream.send, &record).await?;
                    store.sent.fetch_add(1, Ordering::Relaxed);
                }
            }
            match updates.recv().await.map_err(io::Error::other)? {
                Event::RecordChanged(key) => batch = store.data.lock().await.records.read(&key),
                Event::GroupChanged => {
                    batch = store.data.lock().await.records.membership().all().to_vec()
                }
                _ => (),
            }
        }
    };
    let pull = async {
        loop {
            let record: Record = receive(&mut *stream.recv).await?;
            if record.version.is_empty() || record.version.values().any(|n| *n == 0) {
                return Err(invalid());
            }
            note(
                &mut *known.lock().await,
                record.key.clone(),
                record.version.clone(),
            );
            store
                .update(move |data| {
                    if !data.group.contains_key(&peer) {
                        return Err(denied());
                    }
                    let event = match &record.key {
                        Key::Membership(_) | Key::Request(_) => Event::GroupChanged,
                        Key::Progress(_) => Event::RecordChanged(record.key.clone()),
                    };
                    Ok(((), data.records.merge(record).then_some(event)))
                })
                .await?;
        }
    };
    tokio::select! {result=push=>result,result=pull=>result}
}
