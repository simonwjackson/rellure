//! How many decoded buffers a decoder has alive, counted from outside: a
//! stand-in buffer counts itself when it is made and when it is dropped,
//! wherever it is (in the worker, waiting to be taken, or with the reader).
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Clone, Default)]
struct Count {
    now: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
}

impl Count {
    fn now(&self) -> usize {
        self.now.load(Ordering::SeqCst)
    }
    fn most(&self) -> usize {
        self.most.load(Ordering::SeqCst)
    }
}

/// A decoded page, as far as memory goes.
struct Buffer(Count);

impl Buffer {
    fn new(count: &Count) -> Self {
        let now = count.now.fetch_add(1, Ordering::SeqCst) + 1;
        count.most.fetch_max(now, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.0.now.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A decoder whose every decode makes its buffer, says which page it
/// started, and then waits to be told to finish.
struct Slow {
    count: Count,
    started: mpsc::Receiver<u8>,
    finish: mpsc::Sender<()>,
}

impl Slow {
    /// The page whose decode started next, or `None` if none did in time.
    fn started(&self) -> Option<u8> {
        self.started.recv_timeout(Duration::from_millis(300)).ok()
    }

    fn finish(&self, decodes: usize) {
        for _ in 0..decodes {
            self.finish.send(()).unwrap();
        }
    }
}

fn slow() -> (
    Slow,
    impl Fn(&[u8], Option<u32>) -> Option<Buffer> + Send + 'static,
) {
    let count = Count::default();
    let (say, started) = mpsc::channel();
    let (finish, wait) = mpsc::channel::<()>();
    let (made, wait) = (count.clone(), Mutex::new(wait));
    let decode = move |bytes: &[u8], _: Option<u32>| {
        let buffer = Buffer::new(&made);
        say.send(bytes[0]).ok();
        wait.lock().unwrap().recv().ok();
        Some(buffer)
    };
    let slow = Slow {
        count,
        started,
        finish,
    };
    (slow, decode)
}

fn page(number: u8) -> Artwork {
    Arc::from(vec![number])
}

/// Finding 4. Page 1 is forgotten while it is being decoded, and nobody
/// takes results for a while. Its buffer must not wait among the results
/// while pages 2, 3 and 4 are decoded: that is four decoded pages.
#[test]
fn a_page_cancelled_while_it_decodes_is_dropped_before_the_next_ones_are_decoded() {
    let (slow, decode) = slow();
    let decoder: Decoder<u8, Buffer> = Decoder::with(decode, None);
    decoder.ask(1, page(1), None);
    assert_eq!(slow.started(), Some(1));
    decoder.forget(&1);
    for number in 2..=4 {
        decoder.ask(number, page(number), None);
    }
    slow.finish(4);
    assert_eq!(
        [slow.started(), slow.started(), slow.started()],
        [Some(2), Some(3), Some(4)]
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        slow.count.most() <= 3,
        "{} decoded pages were alive",
        slow.count.most()
    );
    assert_eq!(slow.count.now(), 3, "pages 2, 3 and 4 wait to be taken");
    let taken: Vec<u8> = decoder.take().into_iter().map(|(key, _)| key).collect();
    assert_eq!(taken, vec![2, 3, 4]);
}

/// A budget of three counts every decoded page that is alive: the one
/// being decoded, those waiting to be taken, and those the reader shows.
#[test]
fn a_fourth_page_is_not_decoded_until_one_of_three_is_let_go() {
    let (slow, decode) = slow();
    let decoder: Decoder<u8, Buffer> = Decoder::with(decode, Some(3));
    for number in 1..=5 {
        decoder.ask(number, page(number), None);
    }
    slow.finish(5);
    assert_eq!(
        [slow.started(), slow.started(), slow.started()],
        [Some(1), Some(2), Some(3)]
    );
    assert_eq!(slow.started(), None, "three pages wait to be taken");
    // The reader takes the three and shows them: they still count.
    let mut shown = decoder.take();
    assert_eq!(shown.len(), 3);
    assert_eq!(slow.started(), None, "three pages are on screen");
    // The reader lets page 1 go: page 4 is decoded.
    drop(shown.remove(0));
    assert_eq!(slow.started(), Some(4));
    // Page 5 is forgotten while it waits for a place: it is never decoded.
    decoder.forget(&5);
    drop(shown);
    assert_eq!(slow.started(), None);
    let left: Vec<u8> = decoder.take().into_iter().map(|(key, _)| key).collect();
    assert_eq!(left, vec![4]);
    assert!(!decoder.busy());
    assert_eq!(slow.count.most(), 3);
    assert_eq!(slow.count.now(), 0);
}

/// A page whose bytes cannot be read takes no place in the budget.
#[test]
fn a_page_that_cannot_be_decoded_gives_its_place_back() {
    let decoder: Decoder<u8, Buffer> = Decoder::with(|_, _| None, Some(1));
    decoder.ask(1, page(1), None);
    decoder.ask(2, page(2), None);
    let mut answers = vec![];
    for _ in 0..200 {
        answers.extend(
            decoder
                .take()
                .into_iter()
                .map(|(key, image)| (key, image.is_some())),
        );
        if !decoder.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(answers, vec![(1, false), (2, false)]);
}
