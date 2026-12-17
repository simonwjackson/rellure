//! A member's pass keeps its place across turns. Requests for another pass
//! while one runs add one follow-up pass after it, and the identity proofs
//! at the end of a pass take turns like any other work.
use super::identity::comic;
use super::mirror::config;
use super::mirror_member::{cbz, digest, Listing, Member, Reply};
use super::mirror_schedule::one_at_a_time;
use super::*;
use comics_server::mirror::fetch;

fn proof_requests(member: &Member) -> usize {
    member
        .requests()
        .iter()
        .filter(|p| p.contains("/digest/"))
        .count()
}

#[tokio::test]
async fn a_long_paged_pass_reaches_its_last_page_while_passes_are_asked_again() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        std::fs::create_dir_all(dir.path().join("b/library")).unwrap();
        // The timer asks for a new pass twice per turn.
        let copier = fetch::Config {
            interval: Duration::from_millis(150),
            turn_time: Duration::from_millis(300),
            peers_at_once: 1,
            exchange: Duration::from_secs(10),
            idle: Duration::from_secs(10),
            ..config()
        };
        let b = Server::start_with(&dir.path().join("b"), &net, Some(copier)).await;
        let member = Member::open(dir.path(), "member", &net).await;
        let origin = member.node.id().to_string();
        {
            let mut index = member.index.lock().unwrap();
            for n in 0..40 {
                // Valid on the wire, refused (size zero) without a request.
                index.push(json!({
                    "origin": origin, "id": format!("{n:016x}"), "kind": "cbz",
                    "name": format!("Filler {n:03}.cbz"), "bytes": 0,
                    "modifiedSecs": 1_700_000_000, "modifiedNanos": 0,
                    "generation": format!("v3-filler-{n:x}"), "digest": "0".repeat(64),
                }));
            }
        }
        let last = "fffffffffffffff0";
        let bytes = cbz(1, 4_000);
        member.offer(
            last,
            "Last.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        *member.listing.lock().unwrap() = Listing::Paged(1);
        *member.index_delay.lock().unwrap() = Duration::from_millis(100);
        member.pair(&b).await;

        let reached = timeout(Duration::from_secs(30), async {
            while b.store().candidate(last).is_none() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        let pages = member
            .requests()
            .iter()
            .filter(|p| p.starts_with("mirror/v1/index"))
            .count();
        assert!(
            reached.is_ok(),
            "the last page was never read; {pages} index requests"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_second_member_gets_turns_while_the_first_checks_slow_proofs() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        const TITLES: u8 = 10;
        for n in 0..TITLES {
            comic(
                &dir.path().join(format!("b/library/Issue {n:03}.cbz")),
                1,
                n * 20,
            );
        }
        let b = Server::start_with(&dir.path().join("b"), &net, Some(one_at_a_time())).await;

        // The first member offers every local ID at the same size under its
        // own origin, so each needs a proof; each proof takes 400 ms.
        let slow = Member::open(dir.path(), "slow", &net).await;
        for book in b.state.catalog.books().unwrap() {
            let bytes = std::fs::read(&book.source).unwrap();
            slow.offer(
                &book.id,
                &book.source_name,
                &bytes,
                digest(&bytes),
                Reply::Status(404),
            );
        }
        *slow.proof_delay.lock().unwrap() = Duration::from_millis(400);
        slow.pair(&b).await;
        while proof_requests(&slow) == 0 {
            sleep(Duration::from_millis(10)).await;
        }

        let quick = Member::open(dir.path(), "quick", &net).await;
        let item = "00000000000000f9";
        let bytes = cbz(2, 3_000);
        quick.offer(
            item,
            "Quick.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        quick.pair(&b).await;
        let copied = timeout(Duration::from_secs(20), async {
            while b.store().candidate(item).is_none() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(copied.is_ok(), "the second member was never served");
        let asked = proof_requests(&slow);
        assert!(
            asked < TITLES as usize,
            "the second member waited for all {asked} proofs"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_turn_shorter_than_one_step_still_makes_progress() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = super::mirror::empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(4, 300_000);
        let item = "00000000000000fb";
        member.offer(
            item,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        // Every turn is over before its first step could finish.
        let copier = b.copier(fetch::Config {
            turn_time: Duration::from_millis(1),
            ..config()
        });
        let summary = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(summary.copied, vec![item.to_owned()], "{summary:?}");
    })
    .await
    .unwrap();
}
