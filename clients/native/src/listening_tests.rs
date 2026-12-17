use super::*;

fn at(state: fn(String, String) -> Narrating) -> Said {
    Said::Narration(state("k".into(), "c1".into()))
}
fn failed(why: Why) -> Said {
    Said::Narration(Narrating::Failed {
        book: "k".into(),
        chapter: "c1".into(),
        why,
    })
}

#[test]
fn the_control_names_the_sample_and_says_where_it_starts() {
    let idle = face(&Said::Narration(Narrating::Idle));
    assert_eq!(
        idle,
        Face {
            action: "Listen",
            line: "Hear a sample".into(),
            alert: false
        }
    );
    let preparing = face(&at(|book, chapter| Narrating::Preparing { book, chapter }));
    assert_eq!(
        (preparing.action, preparing.line.as_str()),
        ("Stop", "Preparing a sample")
    );
    let shown = |start, done: bool| {
        let (book, chapter) = ("k".to_string(), "c1".to_string());
        face(&Said::Narration(match done {
            false => Narrating::Playing {
                book,
                chapter,
                start,
            },
            true => Narrating::Finished {
                book,
                chapter,
                start,
            },
        }))
    };
    let page = shown(NarrationStart::Point, false);
    assert_eq!(
        (page.action, page.line.as_str()),
        (
            "Stop",
            "Playing a sample from the page you tapped Listen on"
        )
    );
    let chapter = shown(NarrationStart::Chapter, false);
    assert_eq!(chapter.line, "Playing a sample from the chapter's start");
    let done = shown(NarrationStart::Chapter, true);
    assert_eq!(
        (done.action, done.line.as_str()),
        ("Listen", "Played a sample from the chapter's start")
    );
    assert_eq!(
        shown(NarrationStart::Point, true).line,
        "Played a sample from the page you tapped Listen on"
    );
}

#[test]
fn every_failure_says_what_to_do() {
    let server = Failure::Unreachable {
        server: "Hub".into(),
    };
    let cases = [
        (
            failed(Why::Library(Failure::NotOnDevice)),
            "Try again",
            "Connect",
        ),
        (
            failed(Why::Library(server)),
            "Try again",
            "Narration needs Hub.",
        ),
        (
            failed(Why::Library(Failure::NotJoined)),
            "Listen",
            "Devices",
        ),
        (failed(Why::Library(Failure::NotFound)), "Listen", "no text"),
        (
            failed(Why::Library(Failure::Unavailable)),
            "Try again",
            "Try again.",
        ),
        (failed(Why::Stale), "Try again", "Try again."),
        (failed(Why::Player), "Try again", "sound output"),
        (failed(Why::Changed), "Listen", "sample stopped"),
        (Said::NoPlayer, "Listen", "Reinstall"),
    ];
    for (said, action, hint) in cases {
        let shown = face(&said);
        assert!(shown.alert, "{said:?}");
        assert_eq!(shown.action, action, "{said:?}");
        assert!(shown.line.contains(hint), "{}", shown.line);
    }
}

#[test]
fn no_status_promises_a_number_of_sentences() {
    // The server's sentence index runs across the whole publication, so a
    // sample's second sentence can come from the next chapter, and a sample
    // can hold one sentence: every status names a sample, never a count.
    let (book, chapter) = ("k".to_string(), "c1".to_string());
    let mut said = vec![
        Said::NoPlayer,
        Said::Narration(Narrating::Idle),
        Said::Narration(Narrating::Preparing {
            book: book.clone(),
            chapter: chapter.clone(),
        }),
    ];
    for start in [NarrationStart::Point, NarrationStart::Chapter] {
        let (book, chapter) = (book.clone(), chapter.clone());
        said.push(Said::Narration(Narrating::Playing {
            book: book.clone(),
            chapter: chapter.clone(),
            start,
        }));
        said.push(Said::Narration(Narrating::Finished {
            book,
            chapter,
            start,
        }));
    }
    let server = Failure::Unreachable {
        server: "Hub".into(),
    };
    for why in [
        Why::Library(Failure::NotOnDevice),
        Why::Library(server),
        Why::Library(Failure::NotJoined),
        Why::Library(Failure::NotFound),
        Why::Library(Failure::Unavailable),
        Why::Stale,
        Why::Player,
    ] {
        said.push(failed(why));
    }
    for one in &said {
        let line = face(one).line.to_lowercase();
        for count in ["two sentences", "two-sentence", "sentences", "first two"] {
            assert!(!line.contains(count), "{one:?}: {line}");
        }
        let calm = matches!(one, Said::Narration(n) if !matches!(n, Narrating::Failed { .. }));
        if calm {
            assert!(line.contains("sample"), "{one:?}: {line}");
        }
    }
}
