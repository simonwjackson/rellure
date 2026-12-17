mod offer;
use super::records::Entry;
use super::*;

impl From<RpcPage> for Page {
    fn from(p: RpcPage) -> Self {
        Self {
            number: p.page,
            width: p.width,
            height: p.height,
            panels: match p.panels {
                RpcPanels::Trusted(boxes) => Panels::Trusted(
                    boxes
                        .into_iter()
                        .map(|b| Panel {
                            x: b.x,
                            y: b.y,
                            w: b.w,
                            h: b.h,
                        })
                        .collect(),
                ),
                RpcPanels::NotTrusted => Panels::NotTrusted,
                RpcPanels::NotAnalysed => Panels::NotAnalysed,
            },
        }
    }
}
impl From<RpcBlock> for Block {
    fn from(b: RpcBlock) -> Self {
        Self {
            text: b.text,
            blank_lines_before: b.blank_lines_before,
            blank_lines_after: b.blank_lines_after,
            emphasis: Vec::new(),
            language: None,
            kind: match b.kind {
                RpcBlockKind::FirstParagraph => BlockKind::FirstParagraph,
                RpcBlockKind::Paragraph => BlockKind::Paragraph,
                RpcBlockKind::Quotation => BlockKind::Quotation,
                RpcBlockKind::Title => BlockKind::Title,
            },
        }
    }
}
fn label<'a>(toc: &'a [RpcPublicationTocEntry], key: &str, url: &str) -> Option<&'a str> {
    for entry in toc {
        if let Some(target) = &entry.url {
            let path = target.split('#').next()?;
            if path == url || path == key {
                return Some(&entry.label);
            }
        }
        if let Some(name) = label(&entry.children, key, url) {
            return Some(name);
        }
    }
    None
}
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unavailable(e)),
    }
}
fn data(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("data-{}", blake3::hash(key.as_bytes())))
}
impl Device {
    fn folder(&self, e: &Entry) -> PathBuf {
        self.root.join(format!(
            "item-{}-{}",
            blake3::hash(e.id().as_bytes()),
            blake3::hash(e.version().as_bytes())
        ))
    }
    fn directory(&self, id: &str) -> Result<PathBuf> {
        let dir = self.folder(self.records.borrow().entry(id)?);
        fs::create_dir_all(&dir).map_err(unavailable)?;
        Ok(dir)
    }
    pub(super) fn kept(&self, e: &Entry) -> bool {
        self.folder(e).join("kept").is_file()
    }
    // Manifests stay with the record, even when all their payloads age out.
    pub(super) fn evict(&self) -> Result<()> {
        let mut files = Vec::new();
        let mut total = 0;
        for dir in fs::read_dir(&self.root).map_err(unavailable)? {
            let dir = dir.map_err(unavailable)?;
            let name = dir.file_name().to_string_lossy().into_owned();
            // Either book's cache may be in a quarantined ID's folders.
            if !name.starts_with("item-")
                || dir.path().join("kept").exists()
                || self.quarantined_folder(&name)
            {
                continue;
            }
            for file in fs::read_dir(dir.path()).map_err(unavailable)? {
                let file = file.map_err(unavailable)?;
                if !file.file_name().to_string_lossy().starts_with("data-") {
                    continue;
                }
                let meta = file.metadata().map_err(unavailable)?;
                total += meta.len();
                files.push((
                    meta.modified().map_err(unavailable)?,
                    file.path(),
                    meta.len(),
                ));
            }
        }
        files.sort_unstable();
        for (_, path, len) in files {
            if total <= self.limit {
                break;
            }
            fs::remove_file(path).map_err(unavailable)?;
            total -= len;
        }
        Ok(())
    }
    /// The entry of `id` when it lists `content`, the opened item's
    /// `Item::content`. NotFound otherwise: a request for one edition is
    /// never answered from another edition's files or holders, whatever its
    /// generation or text.
    pub(super) fn edition(&self, id: &str, content: &str) -> Result<Entry> {
        let entry = self.records.borrow().entry(id)?.clone();
        if entry.content_key() != content {
            return Err(Failure::NotFound);
        }
        Ok(entry)
    }
    pub(super) async fn pages(
        &self,
        id: &str,
        content: &str,
        revalidate: bool,
    ) -> Result<Vec<RpcPage>> {
        self.check(id).await?;
        if !matches!(self.edition(id, content)?, Entry::Comic(_)) {
            return Err(Failure::NotFound);
        }
        let path = self.directory(id)?.join("pages");
        if let Some(bytes) = read(&path)? {
            let cached: Vec<RpcPage> = serde_json::from_slice(&bytes).map_err(unavailable)?;
            // Analysis finishes after publication. Retry on open, not on every page turn.
            if !revalidate
                || !cached
                    .iter()
                    .any(|p| matches!(p.panels, RpcPanels::NotAnalysed))
            {
                return Ok(cached);
            }
            let pages = self
                .fetch_pages(id, content, &path, Some(&cached))
                .await
                .or(Ok(cached));
            self.edition(id, content)?;
            return pages;
        }
        let pages = self.fetch_pages(id, content, &path, None).await?;
        self.edition(id, content)?;
        Ok(pages)
    }
    async fn fetch_pages(
        &self,
        id: &str,
        content: &str,
        path: &Path,
        previous: Option<&[RpcPage]>,
    ) -> Result<Vec<RpcPage>> {
        let entry = self.edition(id, content)?;
        // A holder of another version, or of a short manifest, never wins.
        let fits = |r: &RpcResponse| {
            holders::same_version(&entry, r)
                && matches!(r, RpcResponse::BookOpen(BookOpenOutcome::Ready(open))
                    if open.pages.len() == open.book.pages as usize && !open.pages.is_empty())
        };
        let request = RpcRequest::BookOpen(BookIdRequest { book_id: id.into() });
        let peers = self.peers().await;
        match self.rpc_where(peers, &request, &fits).await? {
            (Some(_), RpcResponse::BookOpen(BookOpenOutcome::Ready(open))) => {
                // A replaced source must not redirect a kept issue to uncached images.
                if let Some(old) = previous {
                    fn identity(p: &RpcPage) -> (u32, &str) {
                        (p.page, &p.src)
                    }
                    if old.iter().map(identity).ne(open.pages.iter().map(identity)) {
                        return Err(Failure::Unavailable);
                    }
                }
                self.guard(id)?;
                // Still that edition after the wait: only then is it kept.
                self.edition(id, content)?;
                atomic(path, &serde_json::to_vec(&open.pages).map_err(unavailable)?)?;
                Ok(open.pages)
            }
            (_, RpcResponse::BookOpen(BookOpenOutcome::NotFound)) => Err(Failure::NotFound),
            _ => Err(Failure::Unavailable),
        }
    }
    async fn resource(&self, id: &str, content: &str, dir: &Path, url: &str) -> Result<Vec<u8>> {
        let path = data(dir, url);
        if let Some(bytes) = read(&path)? {
            return Ok(bytes);
        }
        let bytes = self.get(url).await?;
        self.guard(id)?;
        self.edition(id, content)?;
        atomic(&path, &bytes)?;
        Ok(bytes)
    }
    pub(super) async fn page(&self, id: &str, content: &str, n: u32) -> Result<Artwork> {
        self.check(id).await?;
        if !matches!(self.edition(id, content)?, Entry::Comic(c) if (1..=c.pages).contains(&n)) {
            return Err(Failure::NotFound);
        }
        let p = self
            .pages(id, content, false)
            .await?
            .into_iter()
            .find(|p| p.page == n)
            .ok_or(Failure::NotFound)?;
        self.guard(id)?;
        self.edition(id, content)?;
        let dir = self.directory(id)?;
        if let Some(bytes) = read(&data(&dir, &p.src))? {
            return Ok(bytes.into());
        }
        let bytes = self.resource(id, content, &dir, &p.src).await?;
        self.edition(id, content)?;
        self.evict()?;
        Ok(bytes.into())
    }
    async fn publication(&self, id: &str, content: &str) -> Result<RpcPublicationManifest> {
        self.check(id).await?;
        let Entry::Book(book) = self.edition(id, content)? else {
            return Err(Failure::NotFound);
        };
        let path = self.directory(id)?.join("publication");
        if let Some(bytes) = read(&path)? {
            return serde_json::from_slice(&bytes).map_err(unavailable);
        }
        let request = RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: id.into(),
            generation: book.generation.clone(),
        });
        let entry = Entry::Book(book);
        let fits = |r: &RpcResponse| holders::same_version(&entry, r);
        let peers = self.peers().await;
        match self.rpc_where(peers, &request, &fits).await? {
            (Some(_), RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open))) => {
                self.guard(id)?;
                self.edition(id, content)?;
                atomic(
                    &path,
                    &serde_json::to_vec(&open.manifest).map_err(unavailable)?,
                )?;
                Ok(open.manifest)
            }
            (_, RpcResponse::PublicationOpen(PublicationOpenOutcome::Absent)) => {
                Err(Failure::NotFound)
            }
            _ => Err(Failure::Unavailable),
        }
    }
    pub(super) async fn contents(&self, id: &str, content: &str) -> Result<Vec<Chapter>> {
        let m = self.publication(id, content).await?;
        Ok(m.reading_order
            .iter()
            .map(|key| {
                let url = m
                    .resources
                    .iter()
                    .find(|r| r.href == *key)
                    .map_or(key.as_str(), |r| r.url.as_str());
                Chapter {
                    key: key.clone(),
                    title: label(&m.table_of_contents, key, url)
                        .unwrap_or(key)
                        .to_owned(),
                }
            })
            .collect())
    }
    /// The chapter's blocks, and whether they came from the network now.
    async fn blocks(
        &self,
        content: &str,
        dir: &Path,
        m: &RpcPublicationManifest,
        key: &str,
    ) -> Result<(Vec<RpcBlock>, bool)> {
        if !m.reading_order.iter().any(|k| k == key) {
            return Err(Failure::NotFound);
        }
        let path = data(dir, &format!("blocks:{key}"));
        if let Some(bytes) = read(&path)? {
            let blocks = serde_json::from_slice(&bytes).map_err(unavailable)?;
            return Ok((blocks, false));
        }
        // Ask for the manifest's version and take blocks only from a holder
        // that names it on the chapter answer: one with the same generation
        // and other bytes opens the publication alike.
        let wanted = m.version.clone();
        let request = RpcRequest::BookChapter(ChapterRequest {
            book_id: m.book_id.clone(),
            generation: m.generation.clone(),
            resource: key.into(),
            version: wanted.clone(),
        });
        let fits = |r: &RpcResponse| holders::chapter_version(wanted.as_deref(), r);
        match self.rpc_where(self.peers().await, &request, &fits).await? {
            (
                Some(_),
                RpcResponse::BookChapter(
                    ChapterOutcome::Ready(blocks)
                    | ChapterOutcome::Versioned(RpcVersionedChapter { blocks, .. }),
                ),
            ) => {
                self.guard(&m.book_id)?;
                self.edition(&m.book_id, content)?;
                atomic(&path, &serde_json::to_vec(&blocks).map_err(unavailable)?)?;
                Ok((blocks, true))
            }
            (_, RpcResponse::BookChapter(ChapterOutcome::NotFound)) => Err(Failure::NotFound),
            _ => Err(Failure::Unavailable),
        }
    }
    pub(super) async fn chapter(&self, id: &str, content: &str, key: &str) -> Result<ChapterText> {
        let m = self.publication(id, content).await?;
        let dir = self.directory(id)?;
        let (blocks, fetched) = self.blocks(content, &dir, &m, key).await?;
        let mut blocks: Vec<Block> = blocks.into_iter().map(Block::from).collect();
        if let Some(html) = self.prose(content, &dir, &m, key, fetched).await {
            crate::emphasis::apply(&mut blocks, &html);
        }
        self.check(id).await?;
        // The generation the edition is listed with: a kept manifest of
        // the same bytes may name the generation it was fetched under.
        let Entry::Book(book) = self.edition(id, content)? else {
            return Err(Failure::NotFound);
        };
        self.evict()?;
        Ok(ChapterText {
            content: content.to_owned(),
            generation: book.generation,
            blocks,
        })
    }
    /// The chapter's source document, for emphasis only. It is fetched only
    /// when the blocks also needed the network, so a cached chapter never
    /// waits on a holder; a missing source leaves the blocks plain.
    async fn prose(
        &self,
        content: &str,
        dir: &Path,
        m: &RpcPublicationManifest,
        key: &str,
        fetch: bool,
    ) -> Option<String> {
        let r = m.resources.iter().find(|r| {
            r.href == key && matches!(r.kind, RpcPublicationResourceKind::ProseDocument)
        })?;
        let bytes = match read(&data(dir, &r.url)) {
            Ok(Some(bytes)) => bytes,
            _ if fetch => self.resource(&m.book_id, content, dir, &r.url).await.ok()?,
            _ => return None,
        };
        String::from_utf8(bytes).ok()
    }
    /// What placing a point needs, for the opened edition `content`: the
    /// chapter's cached blocks (the ones on the page) and its source
    /// document, from the cache or fetched without storing it. None when
    /// either is missing or the device no longer lists that edition. The
    /// edition fixes the bytes, so a kept manifest of them serves whatever
    /// generation it was fetched under.
    pub(super) async fn anchor_inputs(
        &self,
        id: &str,
        content: &str,
        key: &str,
    ) -> Option<(Vec<RpcBlock>, String)> {
        let m = self.publication(id, content).await.ok()?;
        if !m.reading_order.iter().any(|k| k == key) {
            return None;
        }
        let dir = self.directory(id).ok()?;
        let blocks: Vec<RpcBlock> =
            serde_json::from_slice(&read(&data(&dir, &format!("blocks:{key}"))).ok()??).ok()?;
        let r = m.resources.iter().find(|r| {
            r.href == key && matches!(r.kind, RpcPublicationResourceKind::ProseDocument)
        })?;
        let bytes = match read(&data(&dir, &r.url)).ok()? {
            Some(bytes) => bytes,
            None => self.get(&r.url).await.ok()?,
        };
        // Still the opened edition after the wait.
        self.edition(id, content).ok()?;
        Some((blocks, String::from_utf8(bytes).ok()?))
    }
    async fn fetch_all(&self, e: &Entry, dir: &Path) -> Result<()> {
        let content = &e.content_key();
        match e {
            Entry::Comic(_) => {
                for p in self.pages(e.id(), content, false).await? {
                    self.resource(e.id(), content, dir, &p.src).await?;
                }
            }
            Entry::Book(_) => {
                let m = self.publication(e.id(), content).await?;
                for key in &m.reading_order {
                    self.blocks(content, dir, &m, key).await?;
                }
                // Every prose document is also a resource, so a kept chapter
                // keeps its emphasis offline.
                for r in &m.resources {
                    self.resource(e.id(), content, dir, &r.url).await?;
                }
            }
        }
        // Never pin content once its ID is quarantined mid-download.
        self.guard(e.id())?;
        atomic(&dir.join("kept"), b"")
    }
    pub(super) async fn keep(&self, id: &str, enabled: bool) -> Result<bool> {
        // Releasing would delete files that may belong to the other book.
        self.check(id).await?;
        let e = self.records.borrow().entry(id)?.clone();
        if !enabled {
            // Release older generations too, even if the server has replaced
            // the source since the original download.
            let prefix = format!("item-{}-", blake3::hash(id.as_bytes()));
            for item in fs::read_dir(&self.root).map_err(unavailable)? {
                let item = item.map_err(unavailable)?;
                if item.file_name().to_string_lossy().starts_with(&prefix) {
                    fs::remove_dir_all(item.path()).map_err(unavailable)?;
                }
            }
            return Ok(false);
        }
        let dir = self.directory(id)?;
        // Downloads are serialized. Publish the pin only after the final file;
        // interrupted downloads are ordinary evictable entries on restart.
        let result = self.fetch_all(&e, &dir).await;
        self.evict()?;
        result?;
        Ok(true)
    }
}
