//! A book place projected from another library may name that library's
//! publication generation: byte-identical EPUBs at one relative path with
//! different mtimes compile to different generations. Such a place reads
//! back in this library's generation only with proof for the very row the
//! read returned:
//! - the active derivative version names a content version;
//! - the row is bound to it;
//! - the head the row's stamp names (the head it was projected from) is
//!   still a head, is bound to it, is admitted by the identity rule, and is
//!   exactly the place the row shows;
//! - the title's access is open, and the locator passes the write checks
//!   against this library's manifest.
//!
//! Anything else (an unbound row, a head another place supplied, a stale
//! stamp, a different derivative) stays SourceChanged.
use super::contract::{BookPositionWriteRequest, RpcRevision};
use super::dispatch::validate_book_position_request;
use crate::api::AppState;
use crate::epub::publication::PublicationManifest;
use crate::identity::content::{of_place, Binding};
use crate::identity::state::Access;
use crate::model::BookPosition;
use crate::position::BookPlace;
use comics_rpc::{derivative_content_version, BoundRecord, RpcBookPosition};

/// The row's place in the local generation, or None when it is unproven.
pub(super) fn carried_over(
    state: &AppState,
    place: &BookPlace,
    generation: &str,
    version: &str,
) -> Option<BookPosition> {
    let position = &place.position;
    let active = derivative_content_version(version)?;
    let source = place.source.as_ref()?;
    if place.binding.as_deref() != Some(active.as_str())
        || of_place(&source.value) != Binding::Bound(active.clone())
    {
        return None;
    }
    let shown = serde_json::from_slice::<BoundRecord<RpcBookPosition>>(&source.value).ok()?;
    if !shows(&shown.place, position) {
        return None;
    }
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let node = state.positions.node()?;
    let registry = state.positions.identity()?;
    let members: Vec<_> = runtime
        .block_on(node.members())
        .into_iter()
        .map(|m| m.id)
        .collect();
    let (access, authors) = registry.authors(&position.book_id, &members).ok()?;
    if access != Access::Open
        || authors.content() != Some(active.as_str())
        || !authors.admits(source)
    {
        return None;
    }
    let (manifest, _) =
        PublicationManifest::load(&state.cache_root, &position.book_id, version).ok()?;
    let locator = &position.locator;
    let request = BookPositionWriteRequest {
        book_id: position.book_id.clone(),
        generation: generation.to_owned(),
        resource: locator.resource.clone(),
        selector: locator.selector.clone(),
        character_offset: locator.character_offset,
        text_context: locator.text_context.clone(),
        resource_progression: locator.resource_progression,
        chapter_label: locator.chapter_label.clone(),
        chapter_href: locator.chapter_href.clone(),
        whole_book_progression: locator.whole_book_progression,
        base_revision: Some(RpcRevision(position.revision)),
        device_id: position.device_id.clone(),
        force: false,
        version: Some(version.to_owned()),
    };
    validate_book_position_request(&request, &manifest).ok()?;
    let mut local = position.clone();
    local.locator.generation = generation.to_owned();
    Some(local)
}

/// Is the head exactly the place the row shows: every locator field and
/// the device? The revision and the time are this library's own: ProseQL
/// sets `updatedAt` whenever the row is stored. Which head supplied the
/// row is already fixed by the row's stamp.
fn shows(head: &RpcBookPosition, position: &BookPosition) -> bool {
    let (h, p) = (&head.locator, &position.locator);
    head.book_id == position.book_id
        && head.device_id == position.device_id
        && h.generation == p.generation
        && h.resource == p.resource
        && h.selector == p.selector
        && h.character_offset == p.character_offset
        && h.text_context == p.text_context
        && h.resource_progression == p.resource_progression
        && h.chapter_label == p.chapter_label
        && h.chapter_href == p.chapter_href
        && h.whole_book_progression == p.whole_book_progression
}
