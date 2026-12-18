use super::*;

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

#[test]
fn files_go_one_at_a_time_and_the_count_follows() {
    let mut batch = Batch::default();
    batch.take(paths(&["a.cbz", "b.epub", "notes.txt"]));
    assert_eq!(batch.next(), Some(PathBuf::from("a.cbz")));
    assert_eq!(batch.next(), None, "one file at a time");
    assert_eq!(batch.count(), 1);
    batch.answer(Ok(Added::Kept {
        name: "a.cbz".into(),
    }));
    assert_eq!(batch.next(), Some(PathBuf::from("b.epub")));
    batch.answer(Ok(Added::Skipped(Skip::Drm)));
    assert_eq!(batch.next(), Some(PathBuf::from("notes.txt")));
    batch.answer(Err(Failure::Unreachable { server: "x".into() }));
    assert!(batch.done());
    assert_eq!((batch.count(), batch.total), (1, 3));
    assert_eq!(
        batch.skipped,
        vec![
            (
                "b.epub".into(),
                "This book has DRM, so Rellure can't open it.".into()
            ),
            (
                "notes.txt".into(),
                "Rellure couldn't reach your library.".into()
            ),
        ]
    );
}

#[test]
fn files_added_while_it_runs_join_the_end_and_a_done_batch_starts_over() {
    let mut batch = Batch::default();
    batch.take(paths(&["a.cbz"]));
    batch.next();
    batch.take(paths(&["b.cbz"]));
    assert_eq!(batch.total, 2);
    batch.answer(Ok(Added::Kept {
        name: "a.cbz".into(),
    }));
    batch.next();
    batch.answer(Ok(Added::Kept {
        name: "b.cbz".into(),
    }));
    assert!(batch.done());
    batch.take(paths(&["c.cbz"]));
    assert_eq!((batch.total, batch.kept, batch.answered), (1, 0, 0));
}

#[test]
fn a_file_sent_again_goes_before_the_rest() {
    let mut batch = Batch::default();
    batch.take(paths(&["a.cbz", "b.cbz"]));
    batch.next();
    batch.again();
    assert_eq!(batch.next(), Some(PathBuf::from("a.cbz")));
    assert_eq!(batch.answered, 0);
}

#[test]
fn stopping_drops_the_rest_from_the_count() {
    let mut batch = Batch::default();
    batch.take(paths(&["a.cbz", "b.cbz", "c.cbz"]));
    batch.next();
    batch.answer(Ok(Added::Kept {
        name: "a.cbz".into(),
    }));
    batch.next();
    batch.stop();
    assert!(batch.done());
    assert_eq!((batch.count(), batch.total), (1, 1));
}

#[test]
fn folders_give_their_books_at_any_depth_and_chosen_files_go_as_they_are() {
    let dir = std::env::temp_dir().join(format!("rellure-expand-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for file in [
        "b/2.CBZ",
        "b/deep/3.epub",
        "b/cover.jpg",
        "b/.hidden/4.cbz",
        "a.cbr",
    ] {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
    let chosen = vec![dir.join("b"), dir.join("notes.txt")];
    let files = expand(&chosen);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        files,
        vec![
            dir.join("b/2.CBZ"),
            dir.join("b/deep/3.epub"),
            dir.join("notes.txt")
        ]
    );
}
