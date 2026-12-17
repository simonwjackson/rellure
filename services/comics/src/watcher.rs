use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tracing::{debug, warn};

fn should_rescan(kind: EventKind) -> bool {
    match kind {
        // Reading an archive can update atime and arrive as a metadata modify,
        // not only as an Access event. Neither changes library content.
        EventKind::Access(_) | EventKind::Modify(notify::event::ModifyKind::Metadata(_)) => false,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) => true,
        _ => false,
    }
}

/// Watch events are intentionally reduced to a capacity-one signal. Copying one
/// archive can produce hundreds of writes; the worker drains those into one
/// refresh after the file has been quiet for a moment. Access events are
/// ignored so reading archives during ingestion cannot trigger a rescan loop.
pub fn watch_roots(
    root: &Path,
    epub_roots: &[PathBuf],
    rescan_tx: mpsc::Sender<()>,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher =
        notify::recommended_watcher(move |result: notify::Result<notify::Event>| match result {
            Ok(event) if should_rescan(event.kind) => {
                debug!(?event.kind, "library filesystem event");
                let _ = rescan_tx.try_send(());
            }
            Ok(_) => {}
            Err(error) => warn!(%error, "library watcher error"),
        })?;

    watcher.watch(root, RecursiveMode::Recursive)?;
    for epub_root in epub_roots {
        if let Err(error) = watcher.watch(epub_root, RecursiveMode::Recursive) {
            warn!(root = %epub_root.display(), %error, "EPUB root is not watchable; periodic rescans remain active");
        }
    }
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, DataChange, MetadataKind, ModifyKind};
    use notify::EventKind;

    #[test]
    fn ignores_archive_reads_caused_by_ingestion_itself() {
        assert!(!should_rescan(EventKind::Access(AccessKind::Read)));
        assert!(!should_rescan(EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::AccessTime,
        ))));
    }

    #[test]
    fn accepts_content_changes() {
        assert!(should_rescan(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        ))));
        assert!(should_rescan(EventKind::Create(
            notify::event::CreateKind::File
        )));
        assert!(should_rescan(EventKind::Remove(
            notify::event::RemoveKind::File
        )));
    }

    #[test]
    fn unavailable_optional_root_does_not_prevent_other_watches() {
        let directory = std::env::temp_dir().join(format!(
            "comics-watch-roots-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let available = directory.join("available");
        std::fs::create_dir_all(&available).unwrap();
        let (tx, _) = mpsc::channel(1);

        let watcher = watch_roots(&available, &[directory.join("missing")], tx).unwrap();
        let (tx, _) = mpsc::channel(1);
        assert!(watch_roots(&directory.join("missing"), &[], tx).is_err());

        drop(watcher);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
