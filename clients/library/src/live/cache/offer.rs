//! A reader never forwards incoming requests. Resolve only against completed pins.
use super::*;
fn cached<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
impl Device {
    pub(in crate::live) async fn offer_rpc(&self, request: RpcRequest) -> Option<RpcResponse> {
        let asked = match &request {
            RpcRequest::BookOpen(q) => &q.book_id,
            RpcRequest::PublicationOpen(q) => &q.book_id,
            RpcRequest::BookChapter(q) => &q.book_id,
            _ => return None,
        };
        // Silence, not NotFound: this device cannot say which book it holds.
        if self.check(asked).await.is_err() {
            return None;
        }
        let records = self.records.borrow();
        match request {
            RpcRequest::BookOpen(q) => {
                let open = records.entry(&q.book_id).ok().and_then(|e| {
                    let Entry::Comic(book) = e else { return None };
                    if !self.kept(e) {
                        return None;
                    }
                    let pages = cached(&self.folder(e).join("pages"))?;
                    Some(RpcOpenBook {
                        book: book.clone(),
                        pages,
                        version: None,
                    })
                });
                Some(RpcResponse::BookOpen(
                    open.map_or(BookOpenOutcome::NotFound, BookOpenOutcome::Ready),
                ))
            }
            RpcRequest::PublicationOpen(q) => {
                let open = records.entry(&q.book_id).ok().and_then(|e| {
                    let Entry::Book(b) = e else { return None };
                    if !self.kept(e) || q.generation != b.generation {
                        return None;
                    }
                    let manifest = cached(&self.folder(e).join("publication"))?;
                    Some(Box::new(RpcOpenPublication {
                        publication: b.clone(),
                        manifest,
                        base_revision: RpcRevision(0),
                    }))
                });
                Some(RpcResponse::PublicationOpen(open.map_or(
                    PublicationOpenOutcome::Absent,
                    PublicationOpenOutcome::Ready,
                )))
            }
            RpcRequest::BookChapter(q) => {
                let e = records.entry(&q.book_id).ok()?;
                let Entry::Book(b) = e else { return None };
                if !self.kept(e) || q.generation != b.generation {
                    return None;
                }
                // Kept files are this entry's version: answer only a request
                // for it, and name it on the answer.
                if q.version.as_deref().is_some_and(|v| v != e.version()) {
                    return None;
                }
                let blocks = cached(&data(&self.folder(e), &format!("blocks:{}", q.resource)))?;
                Some(RpcResponse::BookChapter(match &q.version {
                    Some(version) => ChapterOutcome::Versioned(RpcVersionedChapter {
                        version: version.clone(),
                        blocks,
                    }),
                    None => ChapterOutcome::Ready(blocks),
                }))
            }
            _ => None,
        }
    }
    pub(in crate::live) async fn offer_bytes(&self, url: &str) -> Option<Vec<u8>> {
        if !url.starts_with('/') {
            return None;
        }
        let (id, bytes) = self
            .records
            .borrow()
            .entries
            .iter()
            .flatten()
            .filter(|e| self.kept(e) && !self.quarantined(e.id()))
            .find_map(|e| {
                Some((
                    e.id().to_owned(),
                    fs::read(data(&self.folder(e), url)).ok()?,
                ))
            })?;
        // A marker may be in the record store before the observer adopts it.
        self.check(&id).await.ok()?;
        Some(bytes)
    }
}
