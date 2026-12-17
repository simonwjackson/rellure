use super::*;
use std::os::unix::fs::symlink;

struct Layout {
    dir: tempfile::TempDir,
}

impl Layout {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["library", "books", "web"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn prepare(&self, cache: &str) -> Result<PathBuf> {
        let (library, books) = (self.path("library"), self.path("books"));
        prepare(&self.path(cache), &[&library, &books], &self.path("web"))
    }

    /// Prepare must fail before it writes anything at `cache`.
    fn refused(&self, cache: &str, must_not_exist: &str) -> String {
        let error = self.prepare(cache).unwrap_err().to_string();
        assert!(
            !self.path(must_not_exist).exists(),
            "{cache} created {must_not_exist}"
        );
        error
    }
}

#[test]
fn a_separate_cache_is_created_and_returned_in_canonical_form() {
    let layout = Layout::new();
    let cache = layout.prepare("state/../state/cache").unwrap();
    assert_eq!(cache, layout.path("state/cache").canonicalize().unwrap());
    assert!(cache.is_dir());
}

#[test]
fn a_cache_inside_a_library_root_or_the_web_folder_is_refused() {
    let layout = Layout::new();
    let error = layout.refused("library/cache", "library/cache");
    assert!(error.contains("library root"), "{error}");
    layout.refused("books/deep/cache", "books/deep");
    let error = layout.refused("web/cache", "web/cache");
    assert!(error.contains("web folder"), "{error}");
}

#[test]
fn a_cache_that_holds_a_library_root_or_the_web_folder_is_refused() {
    let layout = Layout::new();
    assert!(layout.prepare("").is_err(), "the parent of every tree");
    let error = layout.prepare("library").unwrap_err().to_string();
    assert!(error.contains("overlaps"), "{error}");
    assert!(layout.prepare("web").is_err());
}

#[test]
fn links_lead_to_where_the_cache_would_be_written() {
    let layout = Layout::new();
    symlink(layout.path("library"), layout.path("link")).unwrap();
    // An existing link to a root, and a folder not yet created beneath it.
    layout.refused("link", "library/x");
    layout.refused("link/cache", "library/cache");
    // A name that does not exist, then `..`, then a link.
    layout.refused("new/../link/cache", "library/cache");
    assert!(!layout.path("new").exists());
    // A dangling link would be created through by create_dir_all.
    symlink(layout.path("library/planned"), layout.path("dangling")).unwrap();
    layout.refused("dangling", "library/planned");
    layout.refused("dangling/cache", "library/planned");
}

#[test]
fn a_library_root_that_is_not_mounted_yet_is_still_protected() {
    let layout = Layout::new();
    let missing = layout.path("mnt/books");
    let error = prepare(
        &layout.path("mnt/books/cache"),
        &[&layout.path("library"), &missing],
        &layout.path("web"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("library root"), "{error}");
    assert!(!layout.path("mnt").exists());
}

#[test]
fn a_root_given_through_a_link_is_protected_at_its_target() {
    let layout = Layout::new();
    symlink(layout.path("library"), layout.path("configured")).unwrap();
    let error = prepare(
        &layout.path("library/cache"),
        &[&layout.path("configured")],
        &layout.path("web"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("library root"), "{error}");
    assert!(!layout.path("library/cache").exists());
}
