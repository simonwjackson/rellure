use super::*;

const ID: &str = "0000000000000000000000000000000000000000000000000000000000000001";
const SUM: &str = "00000000000000000000000000000000000000000000000000000000000000aa";

const VERSION: &str = "d1-0123456789abcdef0123456789abcdef";

fn ask() -> Ask<'static> {
    Ask {
        book: "book-1",
        generation: "gen_1",
        version: VERSION,
        versioned: true,
        chapter: "one.xhtml",
    }
}
fn start() -> RpcNarrationTimelineSegment {
    RpcNarrationTimelineSegment {
        ordinal: 4,
        resource: "one.xhtml".into(),
        selector: "p:nth-of-type(1)".into(),
        start_offset: 0,
        end_offset: 10,
        estimated_start_ms: 0,
        estimated_duration_ms: 500,
    }
}
fn segment(ordinal: u32, state: RpcNarrationSegmentState) -> RpcNarrationSegment {
    RpcNarrationSegment {
        id: format!("s{ordinal}"),
        ordinal,
        resource: "one.xhtml".into(),
        selector: "p:nth-of-type(1)".into(),
        start_offset: if ordinal == 4 { 0 } else { 10 },
        end_offset: 20,
        text: format!("Sentence {ordinal}."),
        state,
    }
}
fn queued(ms: u32) -> RpcNarrationSegmentState {
    RpcNarrationSegmentState::Queued(RpcNarrationRetry { retry_after_ms: ms })
}
fn window() -> RpcNarrationWindow {
    RpcNarrationWindow {
        id: ID.into(),
        audio_url: format!("/narration/book-1/{VERSION}/windows/{ID}/audio.wav"),
        media_type: "audio/wav".into(),
        bytes: RpcByteLength(48),
        digest: SUM.into(),
        duration_ms: 1_000,
        sample_rate: 24_000,
        starts_ms: vec![0, 500],
        durations_ms: vec![500, 500],
    }
}
fn batch(
    segments: Vec<RpcNarrationSegment>,
    w: Option<RpcNarrationWindow>,
) -> NarrationPrepareOutcome {
    NarrationPrepareOutcome::Ready(RpcNarrationBatch {
        engine: RpcNarrationEngine {
            model_revision: "r".into(),
            model_digest: "m".into(),
            voice: "af_bella".into(),
            voice_digest: "v".into(),
            language_code: "a".into(),
            sample_rate: 24_000,
            format: "wav-pcm16-mono".into(),
        },
        segments,
        window: w,
        stream: None,
    })
}

#[test]
fn queued_sentences_wait_for_the_shortest_retry_within_bounds() {
    let wait = |a, b| match step(
        batch(vec![segment(4, queued(a)), segment(5, queued(b))], None),
        ask(),
        &start(),
    ) {
        Ok(Step::Wait(d)) => d,
        other => panic!("{other:?}"),
    };
    assert_eq!(wait(250, 500), Duration::from_millis(250));
    assert_eq!(wait(5, 9), POLL_MIN);
    assert_eq!(wait(60_000, 90_000), POLL_MAX);
}

#[test]
fn a_window_for_this_generation_ends_the_poll() {
    let ready = segment(4, queued(1));
    match step(
        batch(vec![ready, segment(5, queued(1))], Some(window())),
        ask(),
        &start(),
    ) {
        Ok(Step::Window(w, s)) => assert_eq!((w.id.as_str(), s.len()), (ID, 2)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn answers_that_do_not_fit_the_ask_fail() {
    let fine = || vec![segment(4, queued(1)), segment(5, queued(1))];
    let mut wrong_voice = batch(fine(), None);
    if let NarrationPrepareOutcome::Ready(b) = &mut wrong_voice {
        b.engine.voice = "af_heart".into();
    }
    let failed = RpcNarrationSegmentState::Failed(RpcNarrationFailed {
        failure: RpcFailure::unavailable("worker"),
        retry_after_ms: 10,
    });
    let cases = [
        wrong_voice,
        batch(vec![segment(5, queued(1))], None),
        batch(vec![segment(4, queued(1)), segment(6, queued(1))], None),
        batch(vec![segment(4, failed)], None),
        batch(vec![], None),
        NarrationPrepareOutcome::Disabled(RpcFailure::unavailable("off")),
        NarrationPrepareOutcome::StaleGeneration(RpcStalePublicationGeneration {
            current_generation: "gen_2".into(),
            base_revision: RpcRevision(0),
        }),
    ];
    for outcome in cases {
        assert_eq!(
            step(outcome, ask(), &start()).unwrap_err(),
            Failure::Unavailable
        );
    }
}

#[test]
fn a_window_must_name_this_exact_version_at_the_one_media_path() {
    assert!(check_window(&window(), ask(), 2).is_ok());
    let changed: [fn(&mut RpcNarrationWindow); 11] = [
        |w| w.audio_url = format!("/narration/book-1/gen_0/windows/{ID}/audio.wav"),
        // The same generation is not the same content.
        |w| w.audio_url = format!("/narration/book-1/gen_1/windows/{ID}/audio.wav"),
        |w| {
            w.audio_url = format!(
                "/narration/book-1/d1-ffffffffffffffffffffffffffffffff/windows/{ID}/audio.wav"
            )
        },
        |w| {
            w.audio_url =
                format!("https://example.net/narration/book-1/{VERSION}/windows/{ID}/audio.wav")
        },
        |w| w.id = "../../x".into(),
        |w| w.digest = "short".into(),
        |w| w.media_type = "audio/mpeg".into(),
        |w| w.bytes = RpcByteLength(MAX_WINDOW_BYTES + 1),
        |w| w.starts_ms = vec![0, 500, 900],
        |w| w.starts_ms = vec![100, 500],
        |w| w.durations_ms = vec![500, 600],
    ];
    for change in changed {
        let mut w = window();
        change(&mut w);
        assert!(check_window(&w, ask(), 2).is_err(), "{w:?}");
    }
    assert!(check_window(&window(), ask(), 1).is_err());
}

#[test]
fn audio_must_match_the_announced_length_and_digest() {
    let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
    bytes.resize(48, 0);
    let mut w = window();
    w.digest = blake3::hash(&bytes).to_hex().to_string();
    assert!(check_audio(&bytes, &w).is_ok());
    let mut flipped = bytes.clone();
    flipped[40] ^= 1;
    assert!(check_audio(&flipped, &w).is_err());
    assert!(check_audio(&bytes[..47], &w).is_err());
}

#[test]
fn the_first_sentence_of_the_chapter_starts_narration() {
    let other = RpcNarrationTimelineSegment {
        ordinal: 3,
        resource: "nav.xhtml".into(),
        ..start()
    };
    let timeline = RpcNarrationTimeline {
        book_id: "book-1".into(),
        generation: "gen_1".into(),
        version: Some(VERSION.into()),
        extraction_version: String::new(),
        normalization_version: String::new(),
        index_digest: String::new(),
        estimated_duration_ms: 0,
        segments: vec![
            other,
            start(),
            RpcNarrationTimelineSegment {
                ordinal: 5,
                ..start()
            },
        ],
    };
    assert_eq!(first_sentence(&timeline, ask()).unwrap().ordinal, 4);
    let elsewhere = Ask {
        chapter: "two.xhtml",
        ..ask()
    };
    assert_eq!(
        first_sentence(&timeline, elsewhere).unwrap_err(),
        Failure::NotFound
    );
}

#[test]
fn a_timeline_fits_only_with_the_listed_version() {
    let timeline = |generation: &str, version: Option<&str>| RpcNarrationTimeline {
        book_id: "book-1".into(),
        generation: generation.into(),
        version: version.map(Into::into),
        extraction_version: String::new(),
        normalization_version: String::new(),
        index_digest: String::new(),
        estimated_duration_ms: 0,
        segments: Vec::new(),
    };
    assert!(timeline_fits(&timeline("gen_1", Some(VERSION)), ask()));
    // The same generation from other bytes, or with no version at all.
    let other = "d1-ffffffffffffffffffffffffffffffff";
    assert!(!timeline_fits(&timeline("gen_1", Some(other)), ask()));
    assert!(!timeline_fits(&timeline("gen_1", None), ask()));
    assert!(!timeline_fits(&timeline("gen_2", Some(VERSION)), ask()));
    // An entry from an older server lists no version: the old exchange.
    let legacy = Ask {
        version: "gen_1",
        versioned: false,
        ..ask()
    };
    assert!(timeline_fits(&timeline("gen_1", None), legacy));
    assert!(!timeline_fits(&timeline("gen_1", Some(VERSION)), legacy));
}

#[test]
fn a_point_starts_at_the_sentence_of_its_element_that_holds_it() {
    let at = |ordinal, selector: &str, start_offset, end_offset| RpcNarrationTimelineSegment {
        ordinal,
        selector: selector.into(),
        start_offset,
        end_offset,
        ..start()
    };
    let timeline = RpcNarrationTimeline {
        book_id: "book-1".into(),
        generation: "gen_1".into(),
        version: None,
        extraction_version: String::new(),
        normalization_version: String::new(),
        index_digest: String::new(),
        estimated_duration_ms: 0,
        // Two elements with the same words: only the selector tells them apart.
        segments: vec![
            at(0, "#a", 0, 10),
            at(1, "#a", 11, 20),
            at(2, "#b", 0, 10),
            at(3, "#b", 11, 20),
            at(4, "#c", 0, 5),
        ],
    };
    let ordinal = |selector: &str, offset| {
        let anchor = crate::anchor::Anchor {
            selector: selector.into(),
            offset,
        };
        sentence_at(&timeline, "one.xhtml", &anchor).map(|s| s.ordinal)
    };
    assert_eq!(ordinal("#a", 0), Some(0));
    assert_eq!(ordinal("#a", 12), Some(1));
    assert_eq!(ordinal("#b", 12), Some(3), "the second copy, not the first");
    // Between two sentences: the next one of the element.
    assert_eq!(ordinal("#b", 10), Some(3));
    // Past the element's last sentence: the chapter's next one.
    assert_eq!(ordinal("#b", 25), Some(4));
    // An element the timeline does not list, or another chapter: none.
    assert_eq!(ordinal("#z", 0), None);
    let elsewhere = crate::anchor::Anchor {
        selector: "#a".into(),
        offset: 0,
    };
    assert!(sentence_at(&timeline, "two.xhtml", &elsewhere).is_none());
}
