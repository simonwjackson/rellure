//! A library that fails at first and works later: a server out of reach
//! and its recovery (R21), or a device that cannot write for a while.
//! `InMemoryLibrary` takes its behaviour once, at construction, so two of
//! them stand in for the change: the first requests of a kind go to the one
//! that fails, the rest to the one that works.
use reader_library::*;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Default)]
pub struct OutageConfig {
    /// How many catalog requests fail before the server answers.
    pub failed_catalogs: u32,
    /// How many saves of a place fail before the device takes one.
    pub failed_saves: u32,
    /// How many writes of the text settings fail before one is kept.
    pub failed_settings: u32,
    /// How many admits fail before a device is let in.
    pub failed_admits: u32,
    /// How many removes fail before a member is removed.
    pub failed_removes: u32,
}

pub struct InMemoryOutage {
    down: InMemoryLibrary,
    up: InMemoryLibrary,
    config: OutageConfig,
    catalogs: AtomicU32,
    saves: AtomicU32,
    settings: AtomicU32,
    admits: AtomicU32,
    removes: AtomicU32,
}

impl InMemoryOutage {
    pub fn new(down: InMemoryLibrary, up: InMemoryLibrary, config: OutageConfig) -> Self {
        Self {
            down,
            up,
            config,
            catalogs: AtomicU32::new(0),
            saves: AtomicU32::new(0),
            settings: AtomicU32::new(0),
            admits: AtomicU32::new(0),
            removes: AtomicU32::new(0),
        }
    }

    /// The library that answers this request: the failing one for the
    /// first `failures` requests counted by `asked`.
    fn now(&self, asked: &AtomicU32, failures: u32) -> &InMemoryLibrary {
        match asked.fetch_add(1, Ordering::SeqCst) < failures {
            true => &self.down,
            false => &self.up,
        }
    }
}

impl Library for InMemoryOutage {
    fn devices(&self) -> Reply<Devices> {
        self.up.devices()
    }
    fn rename(&self, name: &str) -> Reply<Devices> {
        self.up.rename(name)
    }
    fn admit(&self, id: &str) -> Reply<Devices> {
        self.now(&self.admits, self.config.failed_admits).admit(id)
    }
    fn remove(&self, id: &str) -> Reply<Devices> {
        self.now(&self.removes, self.config.failed_removes)
            .remove(id)
    }
    fn content_place(&self, id: &str) -> Reply<ContentPlace> {
        self.up.content_place(id)
    }
    fn catalog(&self) -> Reply<Catalog> {
        self.now(&self.catalogs, self.config.failed_catalogs)
            .catalog()
    }
    fn manifest(&self, id: &str, content: &str) -> Reply<Vec<Page>> {
        self.up.manifest(id, content)
    }
    fn page(&self, id: &str, content: &str, number: u32) -> Reply<Artwork> {
        self.up.page(id, content, number)
    }
    fn contents(&self, id: &str, content: &str) -> Reply<Vec<Chapter>> {
        self.up.contents(id, content)
    }
    fn chapter(&self, id: &str, content: &str, key: &str) -> Reply<ChapterText> {
        self.up.chapter(id, content, key)
    }
    fn narration(
        &self,
        id: &str,
        content: &str,
        key: &str,
        from: Option<TextPoint>,
    ) -> Reply<Narration> {
        self.up.narration(id, content, key, from)
    }
    fn narration_current(&self, id: &str, content: &str, version: &str) -> Reply<bool> {
        self.up.narration_current(id, content, version)
    }
    fn progress(&self, id: &str, content: &str) -> Reply<Progress> {
        self.up.progress(id, content)
    }
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress> {
        self.now(&self.saves, self.config.failed_saves)
            .save(id, content, place)
    }
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        self.up.resolve(id, content, shown, choice)
    }
    fn keep(&self, id: &str, enabled: bool) -> Reply<bool> {
        self.up.keep(id, enabled)
    }
    fn preferences(&self) -> Reply<Preferences> {
        self.up.preferences()
    }
    fn set_preferences(&self, value: Preferences) -> Reply<Preferences> {
        let library = self.now(&self.settings, self.config.failed_settings);
        library.set_preferences(value)
    }
    fn add(&self, path: &std::path::Path) -> Reply<Added> {
        self.up.add(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::{self, Home};
    use std::time::Duration;

    #[test]
    fn home_recovers_when_the_server_answers() {
        let failure = Failure::Unreachable {
            server: "Hub".into(),
        };
        let down = Behavior {
            failures: [(Operation::Catalog, failure)].into(),
            ..Default::default()
        };
        let mut seed = Seed::default();
        seed.catalog.items.push(Item {
            id: "a".into(),
            content: String::new(),
            title: "A".into(),
            kind: Kind::Comic {
                issue: "1".into(),
                pages: 6,
            },
            cover: None,
            progress: Progress::Unread,
            kept: false,
        });
        let library = InMemoryOutage::new(
            InMemoryLibrary::new(Seed::default(), down),
            InMemoryLibrary::new(seed, Behavior::default()),
            OutageConfig {
                failed_catalogs: 2,
                ..Default::default()
            },
        );
        for _ in 0..2 {
            let state = home::home(library.catalog().poll(), Duration::ZERO);
            assert_eq!(
                state,
                Home::Down {
                    server: Some("Hub".into())
                }
            );
            assert_eq!(home::ask_again(&state), Some(home::RETRY));
        }
        let state = home::home(library.catalog().poll(), Duration::ZERO);
        assert!(matches!(state, Home::Shelf(shelf) if shelf.cards.len() == 1));
    }
}
