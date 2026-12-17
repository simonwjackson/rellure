//! The server refuses, before it writes anything, a cache folder that
//! overlaps a library root or the served web folder (R42).
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

fn run(cwd: &Path, cache: &str, epub_root: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_comics-server"))
        .current_dir(cwd)
        .args([
            "--root",
            "library",
            "--epub-root",
            epub_root,
            "--web",
            "web",
        ])
        .args(["--cache", cache, "--ingest-only"])
        .env_remove("COMICS_CACHE")
        .env_remove("COMICS_EPUB_ROOTS")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..600 {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    panic!("comics-server did not exit");
}

fn layout() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["library", "books", "web"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    symlink(dir.path().join("library"), dir.path().join("library-link")).unwrap();
    dir
}

#[test]
fn an_overlapping_cache_is_refused_before_any_write() {
    let dir = layout();
    let cwd = dir.path();
    for (cache, created) in [
        ("library/cache", "library/cache"),
        ("./other/../library/cache", "library/cache"),
        ("library-link/cache", "library/cache"),
        ("books/cache", "books/cache"),
        ("web/cache", "web/cache"),
        (".", "instance.lock"),
    ] {
        let output = run(cwd, cache, "books");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{cache}: {stderr}");
        assert!(stderr.contains("overlaps"), "{cache}: {stderr}");
        assert!(!cwd.join(created).exists(), "{cache} wrote {created}");
        assert!(!cwd.join("other").exists());
    }
    // An EPUB root that is not mounted yet is protected where it will be.
    let output = run(cwd, "mnt/books/cache", "mnt/books");
    assert!(!output.status.success());
    assert!(!cwd.join("mnt").exists());
}

#[test]
fn a_separate_relative_cache_is_used() {
    let dir = layout();
    let output = run(dir.path(), "state/cache", "books");
    assert!(output.status.success(), "{output:?}");
    assert!(dir.path().join("state/cache/instance.lock").is_file());
}
