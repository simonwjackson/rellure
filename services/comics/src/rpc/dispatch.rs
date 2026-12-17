use super::contract::*;
use super::listing::{self, Listed, Listing};
use crate::api::{asset_version, version_book_assets, versioned_asset_path, AppState};
use crate::epub::publication::PublicationManifest;
use crate::metadata::{MetadataError, MetadataWrite};
use crate::model::{
    BookPositionLocator, BookPositionOutcome as DomainBookPositionOutcome, BookPositionWrite,
    PositionOutcome, PositionWrite,
};
use crate::position::SourceChanged;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

pub fn dispatch(state: &AppState, request: RpcRequest) -> RpcResponse {
    match request {
        RpcRequest::NodeJoin(_) => RpcResponse::NodeJoin(NodeJoinOutcome::Unavailable),
        RpcRequest::BookChapter(request) => {
            RpcResponse::BookChapter(super::chapter::read(state, request))
        }
        RpcRequest::LibrarySnapshot(_) => {
            RpcResponse::LibrarySnapshot(library_snapshot(state, &listing::everything))
        }
        RpcRequest::BookOpen(request) => RpcResponse::BookOpen(open_book(state, request)),
        RpcRequest::BooksList(_) => RpcResponse::BooksList(list_books(state, &listing::everything)),
        RpcRequest::PublicationOpen(request) => {
            RpcResponse::PublicationOpen(open_publication(state, request))
        }
        RpcRequest::BookPositionRead(request) => {
            RpcResponse::BookPositionRead(read_book_position(state, request))
        }
        RpcRequest::BookPositionWrite(request) => {
            RpcResponse::BookPositionWrite(write_book_position(state, request))
        }
        RpcRequest::NarrationPrepare(request) => {
            RpcResponse::NarrationPrepare(prepare_narration(state, request))
        }
        RpcRequest::NarrationTimeline(request) => {
            RpcResponse::NarrationTimeline(narration_timeline(state, request))
        }
        RpcRequest::MetadataUpdate(request) => {
            RpcResponse::MetadataUpdate(update_metadata(state, request))
        }
        RpcRequest::PositionRead(request) => {
            RpcResponse::PositionRead(read_position(state, request))
        }
        RpcRequest::PositionList(_) => RpcResponse::PositionList(list_positions(state, &|_| true)),
        RpcRequest::PositionWrite(request) => {
            RpcResponse::PositionWrite(write_position(state, request))
        }
        RpcRequest::LibraryRescan(_) => RpcResponse::LibraryRescan(rescan(state)),
        RpcRequest::SystemStatus(_) => RpcResponse::SystemStatus(system_status(state)),
    }
}

/// The comics `listing` lets this caller see. One `Wait` withholds the list.
pub(crate) fn library_snapshot(
    state: &AppState,
    listing: &dyn Fn(Listed<'_>) -> Listing,
) -> LibrarySnapshotOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return LibrarySnapshotOutcome::Scanning;
    }
    let mut books = match state.catalog.books() {
        Ok(books) => books,
        Err(error) => {
            return LibrarySnapshotOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    let mut shown = Vec::with_capacity(books.len());
    for book in books {
        match listing(Listed::Comic(&book)) {
            Listing::Show => shown.push(book),
            Listing::Hide => {}
            Listing::Wait => {
                return LibrarySnapshotOutcome::Unavailable(listing::identity_pending())
            }
        }
    }
    books = shown;
    for book in &mut books {
        state.metadata.apply(book);
    }
    books.sort_by(|left, right| {
        left.series
            .cmp(&right.series)
            .then(left.issue.cmp(&right.issue))
    });
    LibrarySnapshotOutcome::Ready(
        books
            .into_iter()
            .map(|book| {
                // The page version comes from this book record itself (its
                // cover is the first page of the committed pages), and a place
                // is listed only when it is bound to that version's content.
                let version = listed_version(&book);
                let position = version.as_deref().and_then(|version| {
                    let (position, binding) = state.positions.get_bound(&book.id)?;
                    bound_to(binding.as_deref(), version).then(|| position.into())
                });
                let ready = book.pages > 0 && book.ingest_error.is_none();
                RpcLibraryEntry {
                    book: version_book_assets(book).into(),
                    position,
                    ready,
                    version,
                }
            })
            .collect(),
    )
}

/// The content-derived page version a comic's record names: the folder of
/// its cover, `pages/<id>/<version>/<file>`, which ingest sets from the first
/// committed page together with the manifest.
fn listed_version(book: &crate::model::Book) -> Option<String> {
    let cover = book.cover.as_deref()?;
    let mut segments = cover.trim_start_matches('/').split('/');
    let (Some("pages"), Some(_id), Some(version), Some(_file), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    comics_rpc::derivative_content_version(version).map(|_| version.to_owned())
}

/// The prose titles `listing` lets this caller see. One `Wait` withholds
/// the list.
pub(crate) fn list_books(
    state: &AppState,
    listing: &dyn Fn(Listed<'_>) -> Listing,
) -> BooksListOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return BooksListOutcome::Scanning;
    }
    let (mut publications, mut failures) = match state.catalog.prose_catalog(&state.cache_root) {
        Ok(catalog) => catalog,
        Err(error) => {
            return BooksListOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    let mut waiting = false;
    publications.retain(|p| keep(listing(Listed::Publication(p)), &mut waiting));
    failures.retain(|f| keep(listing(Listed::Failure(f)), &mut waiting));
    if waiting {
        return BooksListOutcome::Unavailable(listing::identity_pending());
    }
    BooksListOutcome::Ready(RpcBooks {
        publications: publications.into_iter().map(Into::into).collect(),
        failures: failures.into_iter().map(Into::into).collect(),
    })
}

fn keep(listing: Listing, waiting: &mut bool) -> bool {
    *waiting |= listing == Listing::Wait;
    listing == Listing::Show
}

fn open_publication(state: &AppState, request: PublicationOpenRequest) -> PublicationOpenOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return PublicationOpenOutcome::Scanning;
    }
    let publication = match state.catalog.prose_publication(&request.book_id) {
        Ok(Some(publication)) => publication,
        Ok(None) => {
            return match state.catalog.prose_failure(&request.book_id) {
                Ok(Some(failure)) => PublicationOpenOutcome::Unsupported(failure.into()),
                Ok(None) => PublicationOpenOutcome::Absent,
                Err(error) => {
                    PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
                }
            }
        }
        Err(error) => {
            return PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    let base_revision = match current_book_position_revision(state, &request.book_id) {
        Ok(revision) => revision,
        Err(failure) => return PublicationOpenOutcome::Unavailable(failure),
    };
    if request.generation != publication.generation {
        return PublicationOpenOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation: publication.generation,
            base_revision,
        });
    }
    let version = publication.version.clone();
    let manifest = match PublicationManifest::load(&state.cache_root, &request.book_id, &version)
        .and_then(|(manifest, root)| {
            manifest.validate_complete(&root)?;
            Ok(manifest)
        }) {
        Ok(manifest) => manifest,
        Err(error) => {
            if let Ok(Some(current)) = state.catalog.prose_publication(&request.book_id) {
                if current.generation != request.generation {
                    return PublicationOpenOutcome::StaleGeneration(
                        RpcStalePublicationGeneration {
                            current_generation: current.generation,
                            base_revision: match current_book_position_revision(
                                state,
                                &request.book_id,
                            ) {
                                Ok(revision) => revision,
                                Err(failure) => {
                                    return PublicationOpenOutcome::Unavailable(failure)
                                }
                            },
                        },
                    );
                }
            }
            return PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()));
        }
    };
    let manifest = match publication_manifest(manifest, &publication.generation) {
        Ok(manifest) => manifest,
        Err(error) => {
            return PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(format!(
                "publication manifest exceeds the RPC numeric range: {error}"
            )))
        }
    };
    let generation_guard = match state.catalog.lock_publication_generation() {
        Ok(guard) => guard,
        Err(error) => {
            return PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    if !same_active(
        &generation_guard,
        &request.book_id,
        &request.generation,
        &version,
    ) {
        return match generation_guard.active_generation(&request.book_id) {
            Ok(Some(current_generation)) => {
                PublicationOpenOutcome::StaleGeneration(RpcStalePublicationGeneration {
                    current_generation,
                    base_revision: match current_book_position_revision(state, &request.book_id) {
                        Ok(revision) => revision,
                        Err(failure) => return PublicationOpenOutcome::Unavailable(failure),
                    },
                })
            }
            Ok(None) => match state.catalog.prose_failure(&request.book_id) {
                Ok(Some(failure)) => PublicationOpenOutcome::Unsupported(failure.into()),
                Ok(None) => PublicationOpenOutcome::Absent,
                Err(error) => {
                    PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
                }
            },
            Err(error) => {
                PublicationOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
            }
        };
    }
    PublicationOpenOutcome::Ready(Box::new(RpcOpenPublication {
        publication: publication.into(),
        manifest,
        base_revision,
    }))
}

fn narration_timeline(
    state: &AppState,
    request: NarrationTimelineRequest,
) -> NarrationTimelineOutcome {
    use crate::narration::cache::load_or_build_index;

    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return NarrationTimelineOutcome::Scanning;
    }
    let publication = match state.catalog.prose_publication(&request.book_id) {
        Ok(Some(publication)) => publication,
        Ok(None) => {
            return NarrationTimelineOutcome::Unavailable(RpcFailure::unavailable(
                "publication is absent",
            ))
        }
        Err(error) => {
            return NarrationTimelineOutcome::Unavailable(RpcFailure::unavailable(
                error.to_string(),
            ))
        }
    };
    if publication.generation != request.generation {
        return NarrationTimelineOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation: publication.generation,
            base_revision: current_book_position_revision(state, &request.book_id)
                .unwrap_or(RpcRevision(0)),
        });
    }
    if !state.narration.enabled() {
        return NarrationTimelineOutcome::Disabled(RpcFailure {
            code: "narration-disabled".into(),
            message: "local narration synthesis is not configured".into(),
            retryable: false,
        });
    }
    if publication.language.to_ascii_lowercase().split('-').next() != Some("en") {
        return NarrationTimelineOutcome::UnsupportedLanguage(RpcFailure {
            code: "unsupported-narration-language".into(),
            message: format!("Narration supports English, not {}", publication.language),
            retryable: false,
        });
    }
    let generation_guard = match state.catalog.lock_publication_generation() {
        Ok(guard) => guard,
        Err(error) => {
            return NarrationTimelineOutcome::Unavailable(RpcFailure::unavailable(
                error.to_string(),
            ))
        }
    };
    let version = publication.version.clone();
    if !same_active(
        &generation_guard,
        &request.book_id,
        &request.generation,
        &version,
    ) {
        return NarrationTimelineOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation: generation_guard
                .active_generation(&request.book_id)
                .ok()
                .flatten()
                .unwrap_or_default(),
            base_revision: current_book_position_revision(state, &request.book_id)
                .unwrap_or(RpcRevision(0)),
        });
    }
    let (manifest, root) =
        match PublicationManifest::load(&state.cache_root, &request.book_id, &version) {
            Ok(loaded) => loaded,
            Err(error) => {
                return NarrationTimelineOutcome::Unavailable(RpcFailure::unavailable(
                    error.to_string(),
                ))
            }
        };
    let index = match load_or_build_index(
        &state.cache_root,
        &manifest,
        &root,
        state.narration.max_cache_bytes(),
    ) {
        Ok(index) => index,
        Err(error) => {
            return NarrationTimelineOutcome::Unavailable(RpcFailure::unavailable(
                error.to_string(),
            ))
        }
    };
    if index.segments.len() > 20_000 {
        return NarrationTimelineOutcome::Unavailable(RpcFailure {
            code: "narration-timeline-too-large".into(),
            message: "the publication has too many sentences for a whole-book timeline".into(),
            retryable: false,
        });
    }
    let mut start_ms = 0_u64;
    let segments = index
        .segments
        .iter()
        .map(|segment| {
            let words = segment.text.split_whitespace().count().max(1) as u64;
            let punctuation = segment
                .text
                .chars()
                .filter(|character| matches!(character, '.' | '!' | '?' | ';' | ':'))
                .count() as u64;
            let duration_ms = ((words * 375) + (punctuation * 120)).clamp(500, 60_000);
            let timeline = RpcNarrationTimelineSegment {
                ordinal: segment.ordinal,
                resource: segment.resource.clone(),
                selector: segment.selector.clone(),
                start_offset: segment.start_offset,
                end_offset: segment.end_offset,
                estimated_start_ms: start_ms.try_into().unwrap_or(u32::MAX),
                estimated_duration_ms: duration_ms.try_into().unwrap_or(u32::MAX),
            };
            start_ms = start_ms.saturating_add(duration_ms);
            timeline
        })
        .collect();
    NarrationTimelineOutcome::Ready(RpcNarrationTimeline {
        book_id: index.book_id,
        // Wire generations are place authorities; the index names the version.
        generation: request.generation.clone(),
        version: Some(version),
        extraction_version: index.extraction_version,
        normalization_version: index.normalization_version,
        index_digest: index.digest,
        estimated_duration_ms: start_ms.try_into().unwrap_or(u32::MAX),
        segments,
    })
}

fn prepare_narration(
    state: &AppState,
    request: NarrationPrepareRequest,
) -> NarrationPrepareOutcome {
    use crate::narration::cache::{
        clip_url, load_clip, load_or_build_index, load_or_build_window, stream_id, stream_url,
        window_url,
    };
    use crate::narration::coordinator::QueueState;

    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return NarrationPrepareOutcome::Scanning;
    }
    if request.max_segments == 0 || request.max_segments > 8 || request.selector.is_empty() {
        return NarrationPrepareOutcome::Invalid(RpcFailure {
            code: "invalid-narration-request".into(),
            message: "maxSegments must be between 1 and 8 and selector must be present".into(),
            retryable: false,
        });
    }
    let publication = match state.catalog.prose_publication(&request.book_id) {
        Ok(Some(publication)) => publication,
        Ok(None) => {
            return NarrationPrepareOutcome::Unavailable(RpcFailure::unavailable(
                "publication is absent",
            ))
        }
        Err(error) => {
            return NarrationPrepareOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    if publication.generation != request.generation {
        return NarrationPrepareOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation: publication.generation,
            base_revision: current_book_position_revision(state, &request.book_id)
                .unwrap_or(RpcRevision(0)),
        });
    }
    if !state.narration.enabled() {
        return NarrationPrepareOutcome::Disabled(RpcFailure {
            code: "narration-disabled".into(),
            message: "local narration synthesis is not configured".into(),
            retryable: false,
        });
    }
    if publication.language.to_ascii_lowercase().split('-').next() != Some("en") {
        return NarrationPrepareOutcome::UnsupportedLanguage(RpcFailure {
            code: "unsupported-narration-language".into(),
            message: format!("Narration supports English, not {}", publication.language),
            retryable: false,
        });
    }
    let generation_guard = match state.catalog.lock_publication_generation() {
        Ok(guard) => guard,
        Err(error) => {
            return NarrationPrepareOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    let version = publication.version.clone();
    if !same_active(
        &generation_guard,
        &request.book_id,
        &request.generation,
        &version,
    ) {
        return NarrationPrepareOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation: generation_guard
                .active_generation(&request.book_id)
                .ok()
                .flatten()
                .unwrap_or_default(),
            base_revision: current_book_position_revision(state, &request.book_id)
                .unwrap_or(RpcRevision(0)),
        });
    }
    let (manifest, root) =
        match PublicationManifest::load(&state.cache_root, &request.book_id, &version) {
            Ok(loaded) => loaded,
            Err(error) => {
                return NarrationPrepareOutcome::Unavailable(RpcFailure::unavailable(
                    error.to_string(),
                ))
            }
        };
    let index = match load_or_build_index(
        &state.cache_root,
        &manifest,
        &root,
        state.narration.max_cache_bytes(),
    ) {
        Ok(index) => index,
        Err(error) => {
            return NarrationPrepareOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    let Some(start) = index.locate(
        &request.resource,
        &request.selector,
        request.character_offset,
    ) else {
        return NarrationPrepareOutcome::Invalid(RpcFailure {
            code: "narration-location-not-found".into(),
            message: "the narration locator does not resolve in this publication".into(),
            retryable: false,
        });
    };
    let voice = match request.voice {
        RpcNarrationVoice::AfBella => "af_bella",
        RpcNarrationVoice::AfHeart => "af_heart",
    };
    let Some(engine) = state.narration.engine(voice).cloned() else {
        return NarrationPrepareOutcome::Invalid(RpcFailure {
            code: "unsupported-narration-voice".into(),
            message: "the selected narration voice is unavailable".into(),
            retryable: false,
        });
    };
    let segments: Vec<RpcNarrationSegment> = index.segments[start..]
        .iter()
        .take(request.max_segments as usize)
        .map(|segment| {
            let (id, queue_state) = state
                .narration
                .prepare(&request.book_id, &version, segment, voice)
                .expect("validated narration voice");
            let state = match queue_state {
                QueueState::Ready => {
                    match load_clip(&state.cache_root, &request.book_id, &version, &id) {
                        Ok((clip, _)) => RpcNarrationSegmentState::Ready(RpcNarrationReady {
                            audio_url: clip_url(&request.book_id, &version, &id),
                            media_type: clip.media_type,
                            bytes: RpcByteLength(clip.bytes.try_into().unwrap_or(u32::MAX)),
                            digest: clip.digest,
                            duration_ms: clip.duration_ms.try_into().unwrap_or(u32::MAX),
                            sample_rate: clip.sample_rate,
                        }),
                        Err(error) => RpcNarrationSegmentState::Failed(RpcNarrationFailed {
                            failure: RpcFailure::unavailable(error.to_string()),
                            retry_after_ms: 1000,
                        }),
                    }
                }
                QueueState::Queued => RpcNarrationSegmentState::Queued(RpcNarrationRetry {
                    retry_after_ms: 250,
                }),
                QueueState::Deferred => RpcNarrationSegmentState::Deferred(RpcNarrationRetry {
                    retry_after_ms: 500,
                }),
                QueueState::Failed {
                    message,
                    retry_after_ms,
                } => RpcNarrationSegmentState::Failed(RpcNarrationFailed {
                    failure: RpcFailure::unavailable(message),
                    retry_after_ms,
                }),
            };
            RpcNarrationSegment {
                id,
                ordinal: segment.ordinal,
                resource: segment.resource.clone(),
                selector: segment.selector.clone(),
                start_offset: segment.start_offset,
                end_offset: segment.end_offset,
                text: segment.text.clone(),
                state,
            }
        })
        .collect();
    let window = if !segments.is_empty()
        && segments
            .iter()
            .all(|segment| matches!(segment.state, RpcNarrationSegmentState::Ready(_)))
    {
        let mut built = None;
        for length in (1..=segments.len()).rev() {
            let ids = segments[..length]
                .iter()
                .map(|segment| segment.id.clone())
                .collect::<Vec<_>>();
            if let Ok(window) = load_or_build_window(
                &state.cache_root,
                &request.book_id,
                &version,
                &ids,
                request.sentence_pause_ms.min(1_000),
                state.narration.max_cache_bytes(),
            ) {
                built = Some(window);
                break;
            }
        }
        built.map(|(window, _)| RpcNarrationWindow {
            id: window.window_id.clone(),
            audio_url: window_url(&request.book_id, &version, &window.window_id),
            media_type: window.media_type,
            bytes: RpcByteLength(window.bytes.try_into().unwrap_or(u32::MAX)),
            digest: window.digest,
            duration_ms: window.duration_ms.try_into().unwrap_or(u32::MAX),
            sample_rate: window.sample_rate,
            starts_ms: window.starts_ms,
            durations_ms: window.durations_ms,
        })
    } else {
        None
    };
    let stream_id = stream_id(
        &request.book_id,
        &version,
        &index.digest,
        index.segments[start].ordinal,
        request.sentence_pause_ms.min(1_000),
        &engine,
    );
    let stream = RpcNarrationStream {
        id: stream_id.clone(),
        audio_url: stream_url(
            &request.book_id,
            &version,
            voice,
            index.segments[start].ordinal,
            request.sentence_pause_ms.min(1_000),
            &stream_id,
        ),
        media_type: "audio/mpeg".into(),
        start_ordinal: index.segments[start].ordinal,
    };
    NarrationPrepareOutcome::Ready(RpcNarrationBatch {
        engine: RpcNarrationEngine {
            model_revision: engine.model_revision,
            model_digest: engine.model_digest,
            voice: engine.voice,
            voice_digest: engine.voice_digest,
            language_code: engine.language_code,
            sample_rate: engine.sample_rate,
            format: engine.format,
        },
        segments,
        window,
        stream: Some(stream),
    })
}

/// True while the active publication is still this place generation at
/// this derivative version. A replacement with the same size and mtime
/// keeps the generation and changes the version.
fn same_active(
    guard: &crate::db::catalog::PublicationGenerationGuard<'_>,
    book_id: &str,
    generation: &str,
    version: &str,
) -> bool {
    matches!(
        guard.active(book_id),
        Ok(Some(active)) if active.generation == generation && active.version == version
    )
}

fn current_book_position_revision(
    state: &AppState,
    book_id: &str,
) -> Result<RpcRevision, RpcFailure> {
    state
        .positions
        .book_position_revision(book_id)
        .map(Into::into)
        .map_err(book_position_failure)
}

fn read_book_position(
    state: &AppState,
    request: BookPositionReadRequest,
) -> BookPositionReadOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return BookPositionReadOutcome::Scanning;
    }
    let generation_guard = match state.catalog.lock_publication_generation() {
        Ok(guard) => guard,
        Err(error) => {
            return BookPositionReadOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    let (current_generation, version) = match generation_guard.active(&request.book_id) {
        Ok(Some(active)) => (active.generation, active.version),
        Ok(None) => {
            return match state.catalog.prose_failure(&request.book_id) {
                Ok(Some(failure)) => BookPositionReadOutcome::Unsupported(failure.into()),
                Ok(None) => BookPositionReadOutcome::Absent,
                Err(error) => {
                    BookPositionReadOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
                }
            }
        }
        Err(error) => {
            return BookPositionReadOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    // One read of the row: the place shown and the evidence it carries.
    let place = match state.positions.book_place(&request.book_id) {
        Ok(place) => place,
        Err(error) => return BookPositionReadOutcome::Unavailable(book_position_failure(error)),
    };
    let position = place.as_ref().map(|place| place.position.clone());
    if request.generation != current_generation {
        return BookPositionReadOutcome::SourceChanged(RpcSourceChangedBookPosition {
            previous_generation: position.as_ref().map_or(request.generation, |position| {
                position.locator.generation.clone()
            }),
            current_generation,
            base_revision: position
                .as_ref()
                .map_or(RpcRevision(0), |position| position.revision.into()),
        });
    }
    // A place is restored only on evidence: the read names the version
    // served now, and the row is bound to its content (or carried over with
    // proof). Anything else is no place for this reader, and it gets no
    // revision of a row it may not see.
    let unproven = BookPositionReadOutcome::Missing(RpcMissingBookPosition {
        base_revision: RpcRevision(0),
    });
    if request.version.as_deref() != Some(version.as_str()) {
        return unproven;
    }
    let found = |position: crate::model::BookPosition| {
        BookPositionReadOutcome::Found(RpcFoundBookPosition::new(position.into(), version.clone()))
    };
    match (place, position) {
        (Some(place), Some(position)) if position.locator.generation == current_generation => {
            if bound_to(place.binding.as_deref(), &version) {
                found(position)
            } else {
                unproven
            }
        }
        (Some(place), Some(position)) => {
            match super::place::carried_over(state, &place, &current_generation, &version) {
                Some(local) => found(local),
                None => BookPositionReadOutcome::SourceChanged(RpcSourceChangedBookPosition {
                    previous_generation: position.locator.generation,
                    current_generation,
                    base_revision: position.revision.into(),
                }),
            }
        }
        _ => unproven,
    }
}

/// Is a row bound to the content the derivative `version` was made from?
/// A version that names no content proves nothing.
fn bound_to(binding: Option<&str>, version: &str) -> bool {
    match comics_rpc::derivative_content_version(version) {
        Some(content) => binding == Some(content.as_str()),
        None => false,
    }
}

fn write_book_position(
    state: &AppState,
    request: BookPositionWriteRequest,
) -> BookPositionWriteOutcome {
    if !state.mutations_enabled {
        return BookPositionWriteOutcome::Unavailable(mutation_gate());
    }
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return BookPositionWriteOutcome::Scanning;
    }
    // Preserve the catalog -> reader-state lock order documented by
    // CatalogStore::lock_publication_generation. Keep the guard through commit.
    let generation_guard = match state.catalog.lock_publication_generation() {
        Ok(guard) => guard,
        Err(error) => {
            return BookPositionWriteOutcome::Unavailable(RpcFailure::unavailable(
                error.to_string(),
            ))
        }
    };
    let (current_generation, version) = match generation_guard.active(&request.book_id) {
        Ok(Some(active)) => (active.generation, active.version),
        Ok(None) => {
            return match state.catalog.prose_failure(&request.book_id) {
                Ok(Some(failure)) => BookPositionWriteOutcome::Unsupported(failure.into()),
                Ok(None) => BookPositionWriteOutcome::Absent,
                Err(error) => BookPositionWriteOutcome::Unavailable(RpcFailure::unavailable(
                    error.to_string(),
                )),
            }
        }
        Err(error) => {
            return BookPositionWriteOutcome::Unavailable(RpcFailure::unavailable(
                error.to_string(),
            ))
        }
    };
    if request.generation != current_generation {
        return BookPositionWriteOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation,
            base_revision: match current_book_position_revision(state, &request.book_id) {
                Ok(revision) => revision,
                Err(failure) => return BookPositionWriteOutcome::Unavailable(failure),
            },
        });
    }
    // The save names the publication version it was made on; it is never
    // applied to another one.
    match request.version.as_deref() {
        None => return BookPositionWriteOutcome::Unavailable(version_required()),
        Some(viewed) if viewed != version => {
            return BookPositionWriteOutcome::Unavailable(version_superseded())
        }
        Some(_) => {}
    }
    let manifest = match PublicationManifest::load(&state.cache_root, &request.book_id, &version) {
        Ok((manifest, _root)) => manifest,
        Err(error) => {
            return BookPositionWriteOutcome::Unavailable(RpcFailure::unavailable(
                error.to_string(),
            ))
        }
    };
    if let Err(failure) = validate_book_position_request(&request, &manifest) {
        return BookPositionWriteOutcome::Invalid(failure);
    }
    let locator = BookPositionLocator {
        generation: request.generation,
        resource: request.resource,
        selector: request.selector,
        character_offset: request.character_offset,
        text_context: request.text_context,
        resource_progression: request.resource_progression,
        chapter_label: request.chapter_label,
        chapter_href: request.chapter_href,
        whole_book_progression: request.whole_book_progression,
    };
    // The save binds to the bytes this manifest was compiled from, never to
    // whatever file is on disk now.
    let committed = comics_rpc::derivative_content_version(&version);
    match state.positions.write_book_position_bound(
        &request.book_id,
        BookPositionWrite {
            locator,
            base_revision: request.base_revision.map(|revision| revision.0),
            device_id: request.device_id,
            force: request.force,
        },
        committed.as_deref(),
    ) {
        Ok(Err(SourceChanged)) => BookPositionWriteOutcome::Unavailable(source_changed()),
        Ok(Ok(DomainBookPositionOutcome::Accepted {
            position,
            committed,
        })) => BookPositionWriteOutcome::Accepted(RpcAcceptedBookPosition::new(
            position.into(),
            committed,
        )),
        Ok(Ok(DomainBookPositionOutcome::Conflict { theirs, yours })) => {
            BookPositionWriteOutcome::Conflict(RpcBookPositionConflict {
                theirs: theirs.into(),
                yours: yours.into(),
            })
        }
        Err(error) => BookPositionWriteOutcome::Unavailable(book_position_failure(error)),
    }
}

const MAX_SELECTOR_CHARS: usize = 2048;
const MAX_CONTEXT_CHARS: usize = 1024;
const MAX_CHAPTER_LABEL_CHARS: usize = 512;
const MAX_CHAPTER_HREF_CHARS: usize = 1024;
const MAX_DEVICE_ID_CHARS: usize = 128;

pub(super) fn validate_book_position_request(
    request: &BookPositionWriteRequest,
    manifest: &PublicationManifest,
) -> Result<(), RpcFailure> {
    if request.force && request.base_revision.is_none() {
        return Err(invalid_position(
            "force-requires-revision",
            "forced writes require baseRevision",
        ));
    }
    if request.device_id.trim().is_empty()
        || request.device_id.chars().count() > MAX_DEVICE_ID_CHARS
    {
        return Err(invalid_position("invalid-device", "deviceId is invalid"));
    }
    if request.selector.trim().is_empty()
        || request.selector.chars().count() > MAX_SELECTOR_CHARS
        || request.text_context.chars().count() > MAX_CONTEXT_CHARS
        || request
            .chapter_label
            .as_ref()
            .is_some_and(|label| label.chars().count() > MAX_CHAPTER_LABEL_CHARS)
        || request
            .chapter_href
            .as_ref()
            .is_some_and(|href| href.chars().count() > MAX_CHAPTER_HREF_CHARS)
    {
        return Err(invalid_position(
            "locator-too-large",
            "locator fields are invalid",
        ));
    }
    if !valid_progression(request.resource_progression)
        || !valid_progression(request.whole_book_progression)
    {
        return Err(invalid_position(
            "invalid-progression",
            "progression is out of range",
        ));
    }
    let Some(resource) = manifest.resource(&request.resource) else {
        return Err(invalid_position(
            "unknown-resource",
            "resource is not in the publication manifest",
        ));
    };
    if !manifest
        .reading_order
        .iter()
        .any(|href| href == &request.resource)
        || !matches!(
            resource.kind,
            crate::epub::publication::PublicationResourceKind::ProseDocument { .. }
        )
    {
        return Err(invalid_position(
            "resource-not-readable",
            "resource is not in the reading order",
        ));
    }
    if let Some(chapter_href) = &request.chapter_href {
        let without_fragment = chapter_href.split('#').next().unwrap_or(chapter_href);
        if !without_fragment.is_empty()
            && !manifest
                .reading_order
                .iter()
                .any(|href| href == without_fragment)
            && !toc_contains_url(&manifest.table_of_contents, chapter_href)
        {
            return Err(invalid_position(
                "chapter-not-readable",
                "chapter href is not in the reading order",
            ));
        }
    }
    Ok(())
}

fn book_position_failure(error: crate::position::BookPositionError) -> RpcFailure {
    RpcFailure {
        code: if error.retryable {
            "storage-unavailable".into()
        } else {
            "invalid-position-state".into()
        },
        message: error.message,
        retryable: error.retryable,
    }
}

fn toc_contains_url(
    entries: &[crate::epub::publication::PublicationTocEntry],
    candidate: &str,
) -> bool {
    let candidate_resource = candidate.split('#').next().unwrap_or(candidate);
    entries.iter().any(|entry| {
        entry.url.as_ref().is_some_and(|url| {
            url == candidate || url.split('#').next().unwrap_or(url) == candidate_resource
        }) || toc_contains_url(&entry.children, candidate)
    })
}

fn valid_progression(value: f32) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

fn invalid_position(code: &str, message: &str) -> RpcFailure {
    RpcFailure {
        code: code.into(),
        message: message.into(),
        retryable: false,
    }
}

fn open_book(state: &AppState, request: BookIdRequest) -> BookOpenOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return BookOpenOutcome::NotReady;
    }
    let mut book = match state.catalog.book(&request.book_id) {
        Ok(Some(book)) => book,
        Ok(None) => return BookOpenOutcome::NotFound,
        Err(error) => {
            return BookOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    if book.pages == 0 || book.ingest_error.is_some() {
        return BookOpenOutcome::NotReady;
    }
    let manifest = match state.catalog.manifest(&request.book_id) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => return BookOpenOutcome::NotReady,
        Err(error) => {
            return BookOpenOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    state.metadata.apply(&mut book);
    // Only a content-derived folder name is a version a save can name.
    let derivative = comics_rpc::derivative_content_version(&manifest.generation)
        .map(|_| manifest.generation.clone());
    let version = asset_version(&book.source);
    let pages = manifest
        .pages
        .into_iter()
        .map(|mut page| {
            page.src = versioned_asset_path(&page.src, version.as_deref());
            page.into()
        })
        .collect();
    BookOpenOutcome::Ready(RpcOpenBook {
        book: version_book_assets(book).into(),
        pages,
        version: derivative,
    })
}

fn mutation_gate() -> RpcFailure {
    RpcFailure {
        code: "mutations-disabled".into(),
        message: "application mutations are temporarily disabled".into(),
        retryable: true,
    }
}

fn update_metadata(state: &AppState, request: MetadataUpdateRequest) -> MetadataUpdateOutcome {
    if !state.mutations_enabled {
        return MetadataUpdateOutcome::Unavailable(mutation_gate());
    }
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return MetadataUpdateOutcome::Scanning;
    }
    match state.catalog.book(&request.book_id) {
        Ok(Some(_)) => {}
        Ok(None) => return MetadataUpdateOutcome::NotFound,
        Err(error) => {
            return MetadataUpdateOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    }
    match state.metadata.put(
        &request.book_id,
        MetadataWrite {
            series: request.series,
            issue: request.issue,
            year: request.year,
        },
    ) {
        Ok(metadata) => MetadataUpdateOutcome::Updated(metadata.into()),
        Err(MetadataError::Invalid(message)) => MetadataUpdateOutcome::Invalid(RpcFailure {
            code: "invalid-metadata".into(),
            message,
            retryable: false,
        }),
        Err(MetadataError::Storage(error)) => {
            MetadataUpdateOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    }
}

fn read_position(state: &AppState, request: BookIdRequest) -> PositionReadOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return PositionReadOutcome::Scanning;
    }
    state
        .positions
        .get(&request.book_id)
        .map_or(PositionReadOutcome::Missing, |position| {
            PositionReadOutcome::Found(position.into())
        })
}

/// The stored places whose IDs `shown` lets this caller see.
pub(crate) fn list_positions(
    state: &AppState,
    shown: &dyn Fn(&str) -> bool,
) -> PositionListOutcome {
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return PositionListOutcome::Scanning;
    }
    PositionListOutcome::Ready(
        state
            .positions
            .all()
            .into_iter()
            .filter(|position| shown(&position.book_id))
            .map(|position| (position.book_id.clone(), position.into()))
            .collect::<HashMap<_, _>>(),
    )
}

fn write_position(state: &AppState, request: PositionWriteRequest) -> PositionWriteOutcome {
    if !state.mutations_enabled {
        return PositionWriteOutcome::Unavailable(mutation_gate());
    }
    if !state.initial_scan_complete.load(Ordering::Acquire) {
        return PositionWriteOutcome::Scanning;
    }
    // A cataloged comic: the save names the page version it was read in,
    // which must be the committed one, and binds to those bytes.
    let committed = match committed_pages(state, &request.book_id) {
        // A save that names a version needs that version served now; with
        // no title left it would bind to nothing.
        Ok(Committed::NotATitle) if request.version.is_some() => {
            return PositionWriteOutcome::Unavailable(version_superseded())
        }
        Ok(Committed::NotATitle) => None,
        Ok(Committed::NotReady) => return PositionWriteOutcome::Unavailable(title_not_ready()),
        Ok(Committed::Version(committed)) => match request.version.as_deref() {
            None => return PositionWriteOutcome::Unavailable(version_required()),
            Some(viewed) if viewed != committed => {
                return PositionWriteOutcome::Unavailable(version_superseded())
            }
            Some(_) => comics_rpc::derivative_content_version(&committed),
        },
        Err(error) => {
            return PositionWriteOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
        }
    };
    match state.positions.write_bound(
        &request.book_id,
        PositionWrite {
            page: request.page,
            base_revision: request.base_revision.map(|revision| revision.0),
            device_id: request.device_id,
            force: request.force,
        },
        committed.as_deref(),
    ) {
        Ok(Err(SourceChanged)) => PositionWriteOutcome::Unavailable(source_changed()),
        Ok(Ok(PositionOutcome::Accepted {
            position,
            committed,
        })) => PositionWriteOutcome::Accepted(RpcAcceptedPosition::new(position.into(), committed)),
        Ok(Ok(PositionOutcome::Conflict { theirs, yours })) => {
            PositionWriteOutcome::Conflict(RpcPositionConflict {
                theirs: theirs.into(),
                yours,
            })
        }
        Err(error) => PositionWriteOutcome::Unavailable(RpcFailure::unavailable(error.to_string())),
    }
}

enum Committed {
    /// No catalog entry under this ID: nothing to bind to.
    NotATitle,
    /// A cataloged comic without content-versioned pages yet.
    NotReady,
    /// The page version of the committed pages.
    Version(String),
}

fn committed_pages(state: &AppState, id: &str) -> anyhow::Result<Committed> {
    if state.catalog.book(id)?.is_none() {
        return Ok(Committed::NotATitle);
    }
    Ok(match state.catalog.manifest(id)? {
        Some(m) if comics_rpc::derivative_content_version(&m.generation).is_some() => {
            Committed::Version(m.generation)
        }
        _ => Committed::NotReady,
    })
}

/// Not retryable: a save that names no version cannot say which bytes it
/// was made on. The reader keeps it unsent.
fn version_required() -> RpcFailure {
    RpcFailure {
        code: "version-required".into(),
        message: "the save does not name the version it was made on".into(),
        retryable: false,
    }
}

/// Not retryable: the save was made on bytes the server no longer serves.
/// The reader keeps it unsent; it never lands on the new bytes.
fn version_superseded() -> RpcFailure {
    RpcFailure {
        code: "version-superseded".into(),
        message: "the save was made on a version this server no longer serves".into(),
        retryable: false,
    }
}

/// Retryable: the title has no content-versioned pages yet.
fn title_not_ready() -> RpcFailure {
    RpcFailure {
        code: "title-not-ready".into(),
        message: "the title's pages are not ready for saves yet".into(),
        retryable: true,
    }
}

/// Retryable: the reader reloads the title (after the rescan the new file
/// brings) and saves again.
fn source_changed() -> RpcFailure {
    RpcFailure {
        code: "source-changed".into(),
        message: "the title's file changed since it was opened; reload it".into(),
        retryable: true,
    }
}

fn rescan(state: &AppState) -> RescanOutcome {
    if !state.mutations_enabled {
        return RescanOutcome::Unavailable(mutation_gate());
    }
    match state.rescan_tx.try_send(()) {
        Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(())) => RescanOutcome::Queued,
        Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => {
            RescanOutcome::Unavailable(RpcFailure::unavailable("rescan worker is unavailable"))
        }
    }
}

fn system_status(state: &AppState) -> SystemStatusOutcome {
    match state.catalog.books() {
        Ok(books) => SystemStatusOutcome::Ready(RpcSystemStatus {
            contract_id: CONTRACT_ID.into(),
            ready: state.initial_scan_complete.load(Ordering::Acquire),
            mutations_enabled: state.mutations_enabled,
            books: books.len() as u32,
            library_locations: state.library_locations.clone(),
        }),
        Err(error) => SystemStatusOutcome::Unavailable(RpcFailure::unavailable(error.to_string())),
    }
}
