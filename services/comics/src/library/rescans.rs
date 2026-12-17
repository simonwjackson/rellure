//! The rescan worker: one refresh at a time, on a signal or when a waiting
//! mirror candidate is due for its retry.
use super::Library;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::warn;

/// A copy emits many create and write events. The worker waits this long
/// for quiet after a signal, then drains every duplicate into one refresh.
const QUIET: Duration = Duration::from_millis(750);

/// Least time between the end of one refresh and a retry wakeup, so a
/// refresh that fails before it reaches the candidates cannot spin.
const RETRY_GAP: Duration = Duration::from_secs(1);

enum Wake {
    Signal,
    Retry,
    Closed,
}

/// Refresh `library` on every signal from `receiver`, and at the earliest
/// retry deadline of a waiting candidate, so a candidate that failed for
/// lack of space or another passing reason is tried again with no file
/// event. `refreshed` runs after each refresh that succeeds. Returns when
/// every sender is dropped.
pub async fn run_rescans(
    library: Arc<Library>,
    mut receiver: mpsc::Receiver<()>,
    refreshed: impl Fn() + Send + 'static,
) {
    let mut finished: Option<Instant> = None;
    loop {
        let wake = match library.next_retry() {
            Some(due) => {
                let due = finished.map_or(due, |at| due.max(at + RETRY_GAP));
                tokio::select! {
                    signal = receiver.recv() => signal.map_or(Wake::Closed, |()| Wake::Signal),
                    () = tokio::time::sleep_until(due.into()) => Wake::Retry,
                }
            }
            None => receiver
                .recv()
                .await
                .map_or(Wake::Closed, |()| Wake::Signal),
        };
        match wake {
            Wake::Closed => return,
            Wake::Signal => {
                tokio::time::sleep(QUIET).await;
                while receiver.try_recv().is_ok() {}
            }
            Wake::Retry => {}
        }
        let library = library.clone();
        match tokio::task::spawn_blocking(move || library.refresh()).await {
            Ok(Ok(())) => refreshed(),
            Ok(Err(error)) => warn!(%error, "rescan failed; serving the last complete catalog"),
            Err(error) => warn!(%error, "rescan worker failed; serving the last complete catalog"),
        }
        finished = Some(Instant::now());
    }
}
