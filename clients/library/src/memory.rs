use crate::*;
use std::{collections::HashMap, sync::Mutex, time::Duration};

/// A snapshot plus the available content. Absent content is NotOnDevice
/// offline and NotFound online. Use distinct item IDs across the two shelves.
#[derive(Default)]
pub struct Seed {
    pub devices: Devices,
    /// Item ID to other members' IDs.
    pub holders: HashMap<String, Vec<String>>,
    pub catalog: Catalog,
    pub preferences: Preferences,
    pub manifests: HashMap<String, Vec<Page>>,
    pub pages: HashMap<(String, u32), Artwork>,
    pub contents: HashMap<String, Vec<Chapter>>,
    pub chapters: HashMap<(String, String), Vec<Block>>,
    /// Item ID to the generation its chapters are read for; "1" when absent.
    pub generations: HashMap<String, String>,
    /// (item ID, chapter key) to its first narrated stretch.
    pub narrations: HashMap<(String, String), Narration>,
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum Operation {
    Devices,
    Rename,
    Admit,
    Remove,
    ContentPlace,
    Catalog,
    Manifest,
    Page,
    Contents,
    Chapter,
    Narration,
    NarrationCurrent,
    Progress,
    Save,
    Resolve,
    Keep,
    Preferences,
    SetPreferences,
    Add,
}

/// Success uses Seed, including empty and conflicting snapshots. Offline
/// writes remain Pending. Failures override individual operations before any
/// mutation. Delay applies to delivery of both successes and failures.
#[derive(Default)]
pub struct Behavior {
    pub offline: bool,
    pub delay: Duration,
    pub failures: HashMap<Operation, Failure>,
}

/// Stateful preview implementation. Zero delay answers on the first poll;
/// a delayed reply captures the snapshot at submission, not at delivery.
pub struct InMemoryLibrary {
    seed: Mutex<Seed>,
    behavior: Behavior,
}
impl InMemoryLibrary {
    pub fn new(seed: Seed, behavior: Behavior) -> Self {
        Self {
            seed: Mutex::new(seed),
            behavior,
        }
    }
    /// A catalog revision of book `id`: its narrations are now for
    /// `version`, so audio of any other version is no longer current.
    pub fn revise(&self, id: &str, version: &str) {
        let mut seed = self.seed.lock().unwrap();
        for ((book, _), n) in seed.narrations.iter_mut() {
            if book == id {
                n.version = version.into();
            }
        }
    }
    /// A new generation of book `id`: its chapters now read for
    /// `generation`, so points made on the old ones are stale.
    pub fn republish(&self, id: &str, generation: &str) {
        let mut seed = self.seed.lock().unwrap();
        seed.generations.insert(id.into(), generation.into());
    }
    fn run<T: Send + 'static>(
        &self,
        op: Operation,
        f: impl FnOnce(&mut Seed) -> Result<T, Failure>,
    ) -> Reply<T> {
        let result = match self.behavior.failures.get(&op) {
            Some(e) => Err(e.clone()),
            None => {
                let mut s = self.seed.lock().unwrap();
                if s.devices.join != JoinState::Joined
                    && !matches!(
                        op,
                        Operation::Devices
                            | Operation::Rename
                            | Operation::Preferences
                            | Operation::SetPreferences
                    )
                {
                    Err(Failure::NotJoined)
                } else {
                    f(&mut s)
                }
            }
        };
        let (tx, reply) = Reply::channel();
        let delay = self.behavior.delay;
        if delay.is_zero() {
            let _ = tx.send(result);
        } else {
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                let _ = tx.send(result);
            });
        }
        reply
    }
    fn content<T: Clone>(&self, value: Option<&T>) -> Result<T, Failure> {
        value.cloned().ok_or(if self.behavior.offline {
            Failure::NotOnDevice
        } else {
            Failure::NotFound
        })
    }
    fn saved(&self, place: Place) -> Progress {
        if self.behavior.offline {
            Progress::Pending(place)
        } else {
            Progress::Synced(place)
        }
    }
}
impl Seed {
    /// NotFound unless the catalog lists `id` with `content`.
    fn edition(&self, id: &str, content: &str) -> Result<(), Failure> {
        match self
            .catalog
            .items
            .iter()
            .any(|i| i.id == id && i.content == content)
        {
            true => Ok(()),
            false => Err(Failure::NotFound),
        }
    }
    fn generation(&self, id: &str) -> String {
        self.generations
            .get(id)
            .cloned()
            .unwrap_or_else(|| "1".into())
    }
    fn item(&mut self, id: &str) -> Result<&mut Item, Failure> {
        self.catalog
            .items
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or(Failure::NotFound)
    }
}
impl Library for InMemoryLibrary {
    fn devices(&self) -> Reply<Devices> {
        self.run(Operation::Devices, |s| Ok(s.devices.clone()))
    }
    fn rename(&self, name: &str) -> Reply<Devices> {
        self.run(Operation::Rename, |s| {
            if name.trim().is_empty() || name.len() > 256 || name.contains(char::is_control) {
                return Err(Failure::Unavailable);
            }
            s.devices.name = name.into();
            for m in &mut s.devices.members {
                if m.is_self {
                    m.name = name.into()
                }
            }
            Ok(s.devices.clone())
        })
    }
    fn admit(&self, id: &str) -> Reply<Devices> {
        self.run(Operation::Admit, |s| {
            let d = &mut s.devices;
            let i = d
                .waiting
                .iter()
                .position(|w| w.id == id)
                .ok_or(Failure::NotFound)?;
            let w = d.waiting.remove(i);
            d.members.push(Member {
                // A stale refusal names the attempt, never the admitted member.
                id: format!("member:{}", w.id),
                name: w.name,
                ..Default::default()
            });
            Ok(d.clone())
        })
    }
    fn remove(&self, id: &str) -> Reply<Devices> {
        self.run(Operation::Remove, |s| {
            let d = &mut s.devices;
            if let Some(i) = d.waiting.iter().position(|w| w.id == id) {
                d.waiting.remove(i);
                return Ok(d.clone());
            }
            let i = d
                .members
                .iter()
                .position(|m| m.id == id && !m.is_self)
                .ok_or(Failure::NotFound)?;
            d.members.remove(i);
            Ok(d.clone())
        })
    }
    fn content_place(&self, id: &str) -> Reply<ContentPlace> {
        self.run(Operation::ContentPlace, |s| {
            let on_device = s.item(id)?.kept;
            let mut holders: Vec<_> = s
                .devices
                .members
                .iter()
                .filter(|m| !m.is_self && s.holders.get(id).is_some_and(|ids| ids.contains(&m.id)))
                .cloned()
                .collect();
            holders.sort_by_key(|m| !m.reachable);
            Ok(ContentPlace { on_device, holders })
        })
    }
    fn catalog(&self) -> Reply<Catalog> {
        self.run(Operation::Catalog, |s| Ok(s.catalog.clone()))
    }
    fn manifest(&self, id: &str, content: &str) -> Reply<Vec<Page>> {
        self.run(Operation::Manifest, |s| {
            s.edition(id, content)?;
            self.content(s.manifests.get(id))
        })
    }
    fn page(&self, id: &str, content: &str, number: u32) -> Reply<Artwork> {
        self.run(Operation::Page, |s| {
            s.edition(id, content)?;
            self.content(s.pages.get(&(id.into(), number)))
        })
    }
    fn contents(&self, id: &str, content: &str) -> Reply<Vec<Chapter>> {
        self.run(Operation::Contents, |s| {
            s.edition(id, content)?;
            self.content(s.contents.get(id))
        })
    }
    fn chapter(&self, id: &str, content: &str, key: &str) -> Reply<ChapterText> {
        self.run(Operation::Chapter, |s| {
            s.edition(id, content)?;
            Ok(ChapterText {
                content: content.into(),
                generation: s.generation(id),
                blocks: self.content(s.chapters.get(&(id.into(), key.into())))?,
            })
        })
    }
    /// The seeded narration of the chapter, for the listed edition only. A
    /// point read for that edition and the book's current generation whose
    /// text is the seeded chapter's text at that block starts it there
    /// (`Point`); any other point, or none, at the chapter's start
    /// (`Chapter`).
    fn narration(
        &self,
        id: &str,
        content: &str,
        key: &str,
        from: Option<TextPoint>,
    ) -> Reply<Narration> {
        self.run(Operation::Narration, |s| {
            s.edition(id, content)?;
            let mut n = self.content(s.narrations.get(&(id.into(), key.into())))?;
            let blocks = s.chapters.get(&(id.into(), key.into()));
            let generation = s.generation(id);
            let placed = from.is_some_and(|p| {
                p.content == content
                    && p.generation == generation
                    && blocks
                        .and_then(|b| b.get(p.block))
                        .is_some_and(|b| b.text == p.text && p.text.is_char_boundary(p.byte))
            });
            n.start = match placed {
                true => NarrationStart::Point,
                false => NarrationStart::Chapter,
            };
            Ok(n)
        })
    }
    /// True while the seed lists `content` and holds a narration of `id` at
    /// `version`.
    fn narration_current(&self, id: &str, content: &str, version: &str) -> Reply<bool> {
        self.run(Operation::NarrationCurrent, |s| {
            Ok(s.edition(id, content).is_ok()
                && s.narrations
                    .iter()
                    .any(|((book, _), n)| book == id && n.version == version))
        })
    }
    fn progress(&self, id: &str, content: &str) -> Reply<Progress> {
        self.run(Operation::Progress, |s| {
            let item = s.item(id)?;
            if item.content != content {
                return Err(Failure::NotFound);
            }
            Ok(item.progress.clone())
        })
    }
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress> {
        self.run(Operation::Save, |s| {
            let index = s
                .catalog
                .items
                .iter()
                .position(|i| i.id == id && i.content == content)
                .ok_or(Failure::NotFound)?;
            let mut item = s.catalog.items.remove(index);
            item.progress = match item.progress {
                Progress::Conflict(mut pair) => {
                    pair.local = place;
                    Progress::Conflict(pair)
                }
                _ => self.saved(place),
            };
            s.catalog.items.insert(0, item);
            Ok(s.catalog.items[0].progress.clone())
        })
    }
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        self.run(Operation::Resolve, |s| {
            let item = s.item(id)?;
            if item.content != content {
                return Err(Failure::NotFound);
            }
            if matches!(&item.progress,Progress::Conflict(pair) if *pair == shown) {
                item.progress = match choice {
                    Choice::Local => self.saved(shown.local),
                    Choice::Server => Progress::Synced(shown.server),
                };
            }
            Ok(item.progress.clone())
        })
    }
    fn keep(&self, id: &str, enabled: bool) -> Reply<bool> {
        self.run(Operation::Keep, |s| {
            if enabled {
                match s.item(id)?.kind {
                    Kind::Comic { pages, .. } => {
                        self.content(s.manifests.get(id))?;
                        for n in 1..=pages {
                            self.content(s.pages.get(&(id.into(), n)))?;
                        }
                    }
                    Kind::Book { .. } => {
                        for c in self.content(s.contents.get(id))? {
                            self.content(s.chapters.get(&(id.into(), c.key)))?;
                        }
                    }
                }
            } else if self.behavior.offline {
                s.pages.retain(|(key, _), _| key != id);
                s.chapters.retain(|(key, _), _| key != id);
            }
            s.item(id)?.kept = enabled;
            Ok(enabled)
        })
    }
    fn preferences(&self) -> Reply<Preferences> {
        self.run(Operation::Preferences, |s| Ok(s.preferences))
    }
    fn set_preferences(&self, value: Preferences) -> Reply<Preferences> {
        self.run(Operation::SetPreferences, |s| {
            s.preferences = value;
            Ok(value)
        })
    }
    /// Judged by the file's extension, not its contents: a comic or a book
    /// joins the front of the catalog, unread; one whose title is already
    /// listed is a duplicate. The file is never read.
    fn add(&self, path: &std::path::Path) -> Reply<Added> {
        self.run(Operation::Add, |s| {
            let title = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let extension = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let kind = match extension.as_str() {
                "cbz" | "cbr" | "cb7" | "pdf" => Kind::Comic {
                    issue: String::new(),
                    pages: 1,
                },
                "epub" => Kind::Book { authors: vec![] },
                _ => return Ok(Added::Skipped(Skip::Unsupported)),
            };
            if s.catalog.items.iter().any(|item| item.title == title) {
                return Ok(Added::Skipped(Skip::Duplicate));
            }
            let name = format!("{title}.{extension}");
            s.catalog.items.insert(
                0,
                Item {
                    id: format!("added/{name}"),
                    content: "1".into(),
                    title,
                    kind,
                    cover: None,
                    progress: Progress::Unread,
                    kept: false,
                },
            );
            Ok(Added::Kept { name })
        })
    }
}
