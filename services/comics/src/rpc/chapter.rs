use crate::api::AppState;
use crate::epub::{blocks, publication::PublicationManifest};
use comics_rpc::{ChapterOutcome, ChapterRequest, RpcVersionedChapter};
use std::sync::atomic::Ordering;

pub(super) fn read(state: &AppState, request: ChapterRequest) -> ChapterOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return ChapterOutcome::NotAvailable;
    }
    let ChapterRequest {
        book_id,
        generation,
        resource,
        version: wanted,
    } = request;
    let version = match state.catalog.prose_publication(&book_id) {
        // A named version must be the active one: the generation alone
        // also matches a same-size same-mtime replacement.
        Ok(Some(publication))
            if publication.generation == generation
                && wanted.as_ref().is_none_or(|v| *v == publication.version) =>
        {
            publication.version
        }
        Ok(None) => return ChapterOutcome::NotFound,
        _ => return ChapterOutcome::NotAvailable,
    };
    let Ok((manifest, root)) = PublicationManifest::load(&state.cache_root, &book_id, &version)
    else {
        return ChapterOutcome::NotAvailable;
    };
    // load validates that every reading-order item is a safe prose document.
    if !manifest.reading_order.contains(&resource) {
        return ChapterOutcome::NotFound;
    }
    let Ok(bytes) = manifest.read_verified(&root, &resource) else {
        return ChapterOutcome::NotAvailable;
    };
    let Ok(html) = std::str::from_utf8(&bytes) else {
        return ChapterOutcome::NotAvailable;
    };
    let blocks = blocks::chapter(html);
    // Do not hold the catalog mutation lock across I/O or parsing.
    match state
        .catalog
        .lock_publication_generation()
        .and_then(|guard| guard.active(&book_id))
    {
        Ok(Some(active)) if active.generation == generation && active.version == version => {
            match wanted {
                Some(_) => ChapterOutcome::Versioned(RpcVersionedChapter { version, blocks }),
                None => ChapterOutcome::Ready(blocks),
            }
        }
        _ => ChapterOutcome::NotAvailable,
    }
}
