use super::*;
use std::io::Read;
use std::os::unix::fs::symlink;

fn library() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    std::fs::create_dir_all(root.join("series")).unwrap();
    std::fs::write(root.join("series/Issue.cbz"), b"inside").unwrap();
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    std::fs::write(dir.path().join("outside/secret.cbz"), b"secret").unwrap();
    let root = root.canonicalize().unwrap();
    (dir, root)
}

fn read(opened: Opened) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut file = opened.file;
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes.len() as u64, opened.metadata.len());
    bytes
}

#[test]
fn a_regular_file_beneath_the_root_opens_with_its_own_metadata() {
    let (_dir, root) = library();
    let opened = open_beneath(&root, Path::new("series/Issue.cbz")).unwrap();
    assert!(opened.metadata.is_file());
    assert_eq!(read(opened), b"inside");
}

#[test]
fn a_file_swapped_for_a_link_is_refused() {
    let (dir, root) = library();
    let file = root.join("series/Issue.cbz");
    std::fs::remove_file(&file).unwrap();
    symlink(dir.path().join("outside/secret.cbz"), &file).unwrap();
    assert!(open_beneath(&root, Path::new("series/Issue.cbz")).is_err());
    // A link that stays inside the root is refused too.
    std::fs::write(root.join("series/real.cbz"), b"inside").unwrap();
    std::fs::remove_file(&file).unwrap();
    symlink("real.cbz", &file).unwrap();
    assert!(open_beneath(&root, Path::new("series/Issue.cbz")).is_err());
}

#[test]
fn a_directory_swapped_for_a_link_is_refused() {
    let (dir, root) = library();
    std::fs::rename(root.join("series"), dir.path().join("moved")).unwrap();
    std::fs::create_dir_all(dir.path().join("outside/series")).unwrap();
    std::fs::write(dir.path().join("outside/series/Issue.cbz"), b"secret").unwrap();
    symlink(dir.path().join("outside/series"), root.join("series")).unwrap();
    assert!(open_beneath(&root, Path::new("series/Issue.cbz")).is_err());
}

#[test]
fn only_plain_names_and_regular_files_open() {
    let (_dir, root) = library();
    for bad in [
        "",
        "../outside/secret.cbz",
        "series/../series/Issue.cbz",
        "/etc/passwd",
        "./series/Issue.cbz",
        "series",
    ] {
        assert!(open_beneath(&root, Path::new(bad)).is_err(), "{bad}");
    }
    let fifo = CString::new(root.join("series/pipe.cbz").as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid path string; mkfifo creates one node.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    // A FIFO with no writer would block a plain open; this returns at once.
    assert!(open_beneath(&root, Path::new("series/pipe.cbz")).is_err());
}

#[test]
fn roots_open_only_paths_beneath_a_canonical_configured_root() {
    let (dir, root) = library();
    // The configured root is a link to the library; catalog paths use the
    // canonical form that a scan records.
    let link = dir.path().join("configured");
    symlink(&root, &link).unwrap();
    let roots = Roots::new([link, dir.path().join("not-yet-mounted")]);
    assert_eq!(
        read(roots.open(&root.join("series/Issue.cbz")).unwrap()),
        b"inside"
    );
    let outside = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("outside/secret.cbz");
    assert!(roots.open(&outside).is_err());

    // A root that appears later is found on the next miss.
    let later = dir.path().join("not-yet-mounted");
    std::fs::create_dir_all(&later).unwrap();
    std::fs::write(later.join("Late.cbz"), b"late").unwrap();
    let late = later.canonicalize().unwrap().join("Late.cbz");
    assert_eq!(read(roots.open(&late).unwrap()), b"late");
}

/// Replace the folder at `real` with a link to `decoy`, keeping the old
/// folder beside it, as an attacker could after a scan.
fn swap_for_link(real: &Path, decoy: &Path) {
    let kept = real.with_extension("kept");
    std::fs::rename(real, &kept).unwrap();
    symlink(decoy, real).unwrap();
}

/// A decoy tree with the same relative layout and a file of the same name.
fn decoy(dir: &Path, name: &str) -> PathBuf {
    let decoy = dir.join(name);
    std::fs::create_dir_all(decoy.join("library/series")).unwrap();
    std::fs::write(decoy.join("library/series/Issue.cbz"), b"secret").unwrap();
    std::fs::create_dir_all(decoy.join("series")).unwrap();
    std::fs::write(decoy.join("series/Issue.cbz"), b"secret").unwrap();
    decoy
}

#[test]
fn a_canonical_root_swapped_for_a_link_is_refused_on_every_retry() {
    let (dir, root) = library();
    let roots = Roots::new([root.clone()]);
    let source = root.join("series/Issue.cbz");
    assert_eq!(read(roots.open(&source).unwrap()), b"inside");
    swap_for_link(&root, &decoy(dir.path(), "decoy"));
    for _ in 0..3 {
        assert!(roots.open(&source).is_err());
    }
    assert!(open_beneath(&root, Path::new("series/Issue.cbz")).is_err());
}

#[test]
fn an_ancestor_of_the_root_swapped_for_a_link_is_refused_on_every_retry() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("mount/library");
    std::fs::create_dir_all(root.join("series")).unwrap();
    std::fs::write(root.join("series/Issue.cbz"), b"inside").unwrap();
    let roots = Roots::new([root.clone()]);
    let source = root.join("series/Issue.cbz");
    assert_eq!(read(roots.open(&source).unwrap()), b"inside");
    swap_for_link(&base.join("mount"), &decoy(&base, "decoy"));
    for _ in 0..3 {
        assert!(roots.open(&source).is_err());
    }
    // A link beside the root, reached by the same name, is refused too.
    std::fs::remove_file(base.join("mount")).unwrap();
    std::fs::create_dir_all(base.join("mount")).unwrap();
    symlink(base.join("decoy/library"), base.join("mount/library")).unwrap();
    assert!(roots.open(&source).is_err());
}
