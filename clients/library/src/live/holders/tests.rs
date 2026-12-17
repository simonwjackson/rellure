use super::*;
use std::{cell::Cell, rc::Rc};
use tokio::time::sleep;

const SPREAD: Spread = Spread {
    width: 2,
    stagger: Duration::from_millis(400),
};
/// How a configured holder answers: after `delay`, or never.
#[derive(Clone, Copy)]
enum Holder {
    Answers(u64, Duration),
    Misses(Duration),
    Stalls,
}
struct Gauge {
    running: Cell<usize>,
    peak: Cell<usize>,
    started: Cell<usize>,
    dropped: Cell<usize>,
}
struct Running(Rc<Gauge>);
impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.set(self.0.running.get() - 1);
        self.0.dropped.set(self.0.dropped.get() + 1);
    }
}
fn holders(gauge: &Rc<Gauge>) -> impl FnMut(Holder) -> Attempt<'static, Verdict<u64>> {
    let gauge = gauge.clone();
    move |holder| {
        let g = gauge.clone();
        g.started.set(g.started.get() + 1);
        g.running.set(g.running.get() + 1);
        g.peak.set(g.peak.get().max(g.running.get()));
        Box::pin(async move {
            let _running = Running(g);
            match holder {
                Holder::Answers(v, delay) => {
                    sleep(delay).await;
                    Verdict::Accept(v)
                }
                Holder::Misses(delay) => {
                    sleep(delay).await;
                    Verdict::Miss
                }
                Holder::Stalls => std::future::pending().await,
            }
        })
    }
}
fn gauge() -> Rc<Gauge> {
    Rc::new(Gauge {
        running: Cell::new(0),
        peak: Cell::new(0),
        started: Cell::new(0),
        dropped: Cell::new(0),
    })
}
fn accepted(found: Found<Holder, u64>) -> Option<u64> {
    match found {
        Found::Accepted(_, v) => Some(v),
        _ => None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_holder_yields_after_the_stagger_and_is_dropped() {
    let g = gauge();
    let start = Instant::now();
    let peers = [Holder::Stalls, Holder::Answers(7, Duration::ZERO)];
    let found = first(peers, SPREAD, holders(&g)).await;
    assert_eq!(accepted(found), Some(7));
    let waited = start.elapsed();
    assert!(
        waited >= SPREAD.stagger && waited < SPREAD.stagger * 2,
        "{waited:?}"
    );
    assert_eq!((g.started.get(), g.dropped.get()), (2, 2));
}

#[tokio::test(start_paused = true)]
async fn a_failed_holder_starts_the_next_at_once() {
    let g = gauge();
    let start = Instant::now();
    let peers = [
        Holder::Misses(Duration::from_millis(10)),
        Holder::Answers(3, Duration::ZERO),
    ];
    assert_eq!(accepted(first(peers, SPREAD, holders(&g)).await), Some(3));
    assert!(start.elapsed() < SPREAD.stagger, "{:?}", start.elapsed());
}

#[tokio::test(start_paused = true)]
async fn never_more_than_width_attempts_run_and_later_ones_never_start() {
    let g = gauge();
    let peers = [
        Holder::Stalls,
        Holder::Stalls,
        Holder::Answers(1, Duration::ZERO),
        Holder::Answers(2, Duration::ZERO),
    ];
    let found = tokio::time::timeout(Duration::from_secs(5), first(peers, SPREAD, holders(&g)));
    assert!(found.await.is_err());
    assert_eq!(g.peak.get(), 2);
    assert_eq!(g.started.get(), 2);
    assert_eq!(g.running.get(), 0, "timeout dropped every attempt");
}

#[tokio::test(start_paused = true)]
async fn the_first_answer_to_end_wins_over_member_order() {
    let g = gauge();
    let peers = [
        Holder::Answers(1, Duration::from_secs(3)),
        Holder::Answers(2, Duration::from_secs(1)),
    ];
    assert_eq!(accepted(first(peers, SPREAD, holders(&g)).await), Some(2));
    assert_eq!(g.running.get(), 0);
}

#[tokio::test(start_paused = true)]
async fn fallback_only_when_nobody_accepts() {
    let answers = |v: Vec<Verdict<u8>>| {
        let mut v = v.into_iter();
        move |_: u8| -> Attempt<'static, Verdict<u8>> {
            let next = v.next().unwrap();
            Box::pin(async move { next })
        }
    };
    let found = first(
        [0, 1, 2],
        SPREAD,
        answers(vec![
            Verdict::Fallback(9),
            Verdict::Miss,
            Verdict::Accept(4),
        ]),
    )
    .await;
    assert!(matches!(found, Found::Accepted(2, 4)));
    let found = first(
        [0, 1],
        SPREAD,
        answers(vec![Verdict::Miss, Verdict::Fallback(9)]),
    )
    .await;
    assert!(matches!(found, Found::Fallback(9)));
    let found = first([0], SPREAD, answers(vec![Verdict::Miss])).await;
    assert!(matches!(found, Found::Missing));
    let none: [u8; 0] = [];
    assert!(matches!(
        first(none, SPREAD, answers(vec![])).await,
        Found::Missing
    ));
}

#[tokio::test(start_paused = true)]
async fn probes_collect_every_holder() {
    let mut seen = drive(
        [3u8, 1, 2, 5, 4],
        PROBE,
        |p| -> Attempt<'static, u8> {
            Box::pin(async move {
                sleep(Duration::from_millis(p.into())).await;
                p
            })
        },
        {
            let mut all = Vec::new();
            move |_, v| {
                all.push(v);
                if all.len() == 5 {
                    ControlFlow::Break(all.clone())
                } else {
                    ControlFlow::Continue(())
                }
            }
        },
    )
    .await
    .unwrap();
    seen.sort();
    assert_eq!(seen, [1, 2, 3, 4, 5]);
}
