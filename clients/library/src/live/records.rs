use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Entry {
    Comic(RpcBook),
    Book(RpcBookPublication),
}
impl Entry {
    pub fn id(&self) -> &str {
        match self {
            Self::Comic(b) => &b.id,
            Self::Book(b) => &b.id,
        }
    }
    pub fn version(&self) -> &str {
        match self {
            Self::Comic(b) => b.cover.as_deref().unwrap_or_default(),
            // The derivative version names cached publication files; an
            // older server sends none, and its generation names them.
            Self::Book(b) => b.version.as_deref().unwrap_or(&b.generation),
        }
    }
    /// The opaque `Item::content` of this listing: generation, derivative
    /// version and content version, all of which a replacement may change.
    pub fn content_key(&self) -> String {
        let generation = match self {
            Self::Comic(_) => "",
            Self::Book(b) => b.generation.as_str(),
        };
        let content = self.content_version().unwrap_or_default();
        format!("{generation}|{}|{content}", self.version())
    }
    /// True when `other` lists the same content: generation, derivative
    /// version and content version. A same-size same-mtime replacement
    /// keeps the generation and changes the rest.
    pub fn same_content(&self, other: &Self) -> bool {
        let generation = |e: &Self| match e {
            Self::Comic(_) => None,
            Self::Book(b) => Some(b.generation.clone()),
        };
        self.id() == other.id()
            && std::mem::discriminant(self) == std::mem::discriminant(other)
            && self.version() == other.version()
            && self.content_version() == other.content_version()
            && generation(self) == generation(other)
    }
    pub fn generation_for(&self, place: &Place) -> Result<Option<String>> {
        match (self, place) {
            (
                Self::Book(book),
                Place::Book {
                    chapter,
                    chapter_share,
                    book_share,
                },
            ) if !chapter.is_empty()
                && (0.0..=1.0).contains(chapter_share)
                && (0.0..=1.0).contains(book_share) =>
            {
                Ok(Some(book.generation.clone()))
            }
            (Self::Comic(comic), Place::Comic { page }) if (1..=comic.pages).contains(page) => {
                Ok(None)
            }
            _ => Err(Failure::NotFound),
        }
    }
    pub fn cover(&self) -> Option<&str> {
        match self {
            Self::Comic(b) => b.cover.as_deref(),
            Self::Book(b) => b.cover.as_deref(),
        }
    }
    fn item(&self, progress: Progress, kept: bool, cover: Option<Artwork>) -> Item {
        let (title, kind) = match self {
            Self::Comic(b) => (
                b.series.clone(),
                Kind::Comic {
                    issue: b.issue.clone().unwrap_or_default(),
                    pages: b.pages,
                },
            ),
            Self::Book(b) => (
                b.title.clone(),
                Kind::Book {
                    authors: b.authors.clone(),
                },
            ),
        };
        Item {
            id: self.id().into(),
            content: self.content_key(),
            title,
            kind,
            progress,
            kept,
            cover,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "TextSize")]
enum Size {
    Small,
    Medium,
    Large,
    ExtraLarge,
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "PageColour")]
enum Colour {
    Dark,
    Paper,
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "Preferences")]
struct Settings {
    #[serde(with = "Size")]
    size: TextSize,
    #[serde(with = "Colour")]
    colour: PageColour,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Records {
    server: String,
    pub device_id: String,
    #[serde(with = "Settings")]
    pub prefs: Preferences,
    pub entries: Option<Vec<Entry>>,
    #[serde(default)]
    locations: Vec<String>,
    #[serde(default)]
    pub last_seen: HashMap<String, u64>,
    #[serde(default)]
    pub offers: HashMap<String, Vec<String>>,
    /// M1 rows, kept as they are and never shown or published (migrate.rs).
    #[serde(default)]
    pub positions: HashMap<String, serde_json::Value>,
    #[serde(default)]
    pub pipelines: HashMap<String, u32>,
    #[serde(default)]
    pub recent: Vec<String>,
    /// Members that answered a complete catalog over an authenticated node
    /// stream. Only these may endorse conflict evidence here.
    #[serde(default)]
    pub libraries: std::collections::BTreeSet<String>,
    /// Unbound places this build wrote, per item, with their entry version,
    /// recorded at write time. The only unbound places shown (binding.rs).
    #[serde(default)]
    pub written: HashMap<String, Vec<super::binding::Owned>>,
    /// What a preview build kept as `owned`. It mixed places written then
    /// with heads it paired on open with whatever entry was cached, and
    /// the two cannot be told apart. Kept as it is; never trusted.
    #[serde(default, rename = "owned", skip_serializing_if = "Option::is_none")]
    #[allow(dead_code)] // Read only by serde, which writes it back.
    preview_owned: Option<serde_json::Value>,
}
impl Records {
    pub fn check_introduction(&self, server: &str) -> Result<()> {
        if self.server.trim_end_matches('/') != server {
            tracing::error!("device store belongs to a different introduction server");
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
    pub fn load(root: &Path, server: &str) -> Result<Self> {
        match fs::read(root.join("records.json")) {
            Ok(bytes) => {
                let records: Self = serde_json::from_slice(&bytes).map_err(unavailable)?;

                Ok(records)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                server: server.into(),
                device_id: format!(
                    "native-{}",
                    time::OffsetDateTime::now_utc().unix_timestamp_nanos()
                ),
                prefs: Preferences::default(),
                entries: None,
                locations: Vec::new(),
                positions: HashMap::new(),
                pipelines: HashMap::new(),
                recent: Vec::new(),
                offers: HashMap::new(),
                last_seen: HashMap::new(),
                libraries: Default::default(),
                written: HashMap::new(),
                preview_owned: None,
            }),
            Err(e) => Err(unavailable(e)),
        }
    }
    pub fn entry(&self, id: &str) -> Result<&Entry> {
        self.entries
            .iter()
            .flatten()
            .find(|b| b.id() == id)
            .ok_or(Failure::NotFound)
    }
}
impl Device {
    pub(super) fn update<T>(&self, edit: impl FnOnce(&mut Records) -> Result<T>) -> Result<T> {
        let mut next = self.records.borrow().clone();
        let value = edit(&mut next)?;
        atomic(
            &self.root.join("records.json"),
            &serde_json::to_vec(&next).map_err(unavailable)?,
        )?;
        self.records.replace(next);
        Ok(value)
    }
    pub(super) fn cover_path(&self, url: &str) -> PathBuf {
        self.root
            .join(format!("cover-{}", blake3::hash(url.as_bytes())))
    }
    async fn refresh(&self) -> Result<()> {
        let holders::CatalogRead {
            comics,
            books,
            status,
        } = self.read_catalog().await?;
        let mut entries = Vec::new();
        let mut pipelines = HashMap::new();
        for c in comics {
            if let Some(position) = c.position {
                pipelines.insert(c.book.id.clone(), position.pipeline_version);
            }
            entries.push(Entry::Comic(c.book));
        }
        entries.extend(books.publications.into_iter().map(Entry::Book));
        self.update(|records| {
            // Older servers omit locations. Keep the last known roots in that case.
            if let Some(info) = status {
                if !info.library_locations.is_empty() {
                    records.locations = info.library_locations;
                }
            }
            records.pipelines.extend(pipelines);
            records.entries = Some(entries.clone());
            Ok(())
        })?;
        let covers = entries.iter().filter(|e| !self.quarantined(e.id()));
        for url in covers.filter_map(Entry::cover) {
            let path = self.cover_path(url);
            if !path.exists() {
                match self.get(url).await {
                    Ok(data) => atomic(&path, &data)?,
                    Err(Failure::NotOnDevice) => break,
                    Err(_) => continue,
                }
            }
        }
        Ok(())
    }
    pub(super) async fn catalog(&self) -> Result<Catalog> {
        if let Err(error) = self.refresh().await {
            if self.records.borrow().entries.is_none() {
                return Err(match error {
                    Failure::NotOnDevice => Failure::Unreachable {
                        server: self.server.clone(),
                    },
                    other => other,
                });
            }
        }
        let entries = self.records.borrow().entries.clone().unwrap_or_default();
        let mut items = Vec::new();
        for entry in entries {
            if self.check(entry.id()).await.is_err() {
                // Listed so the person can find it, but with no place, pin or
                // cover that may belong to the other book.
                items.push(entry.item(Progress::Unread, false, None));
                continue;
            }
            let cover = entry
                .cover()
                .and_then(|url| fs::read(self.cover_path(url)).ok())
                .map(Artwork::from);
            let progress = self.progress(entry.id(), &entry.content_key()).await?;
            items.push(entry.item(progress, self.kept(&entry), cover));
        }
        // Display recency follows observed commits. Clocks never order records.
        let state = self.records.borrow();
        items.sort_by_key(|i| {
            state
                .recent
                .iter()
                .position(|id| *id == i.id)
                .unwrap_or(usize::MAX)
        });
        Ok(Catalog {
            items,
            locations: self.records.borrow().locations.clone(),
        })
    }
}
