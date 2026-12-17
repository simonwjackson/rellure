//! Image decoding off the UI thread. One worker thread per `Decoder`, so
//! at most one image is being decoded for it at any time. A decoder can
//! have a budget: a hard limit on the decoded images it has alive.
use image::{ColorType, DynamicImage, ImageDecoder, ImageReader};
use reader_library::Artwork;
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::cell::Cell;
use std::collections::HashSet;
use std::hash::Hash;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

/// Decoded pixels. They cross threads; an `Image` is made from them on the
/// UI thread.
pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// Decode encoded bytes. With `widest`, a wider image is scaled down to that
/// width. `None` when the bytes are not an image this build can read.
pub fn decode(bytes: &[u8], widest: Option<u32>) -> Option<Pixels> {
    let reader = ImageReader::new(Cursor::new(bytes));
    let decoder = reader.with_guessed_format().ok()?.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let fits = widest.is_none_or(|most| width <= most);
    if fits && decoder.color_type() == ColorType::Rgb8 {
        // Straight into the buffer the UI will show: no second copy.
        let mut pixels = Pixels::new(width, height);
        decoder.read_image(pixels.make_mut_bytes()).ok()?;
        return Some(pixels);
    }
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(most) = widest.filter(|most| width > *most) {
        image = image.thumbnail(most.max(1), u32::MAX);
    }
    let image = image.into_rgb8();
    let (width, height) = image.dimensions();
    Some(Pixels::clone_from_slice(image.as_raw(), width, height))
}

struct Job<K> {
    key: K,
    bytes: Artwork,
    widest: Option<u32>,
}

/// How many decoded images of one decoder may be alive at once.
struct Budget {
    left: Mutex<usize>,
    freed: Condvar,
}

impl Budget {
    /// Wait for a place. `None` when `still` says the image is no longer
    /// wanted, so the worker never waits for a place nobody needs.
    fn take(self: &Arc<Self>, still: impl Fn() -> bool) -> Option<Slot> {
        loop {
            {
                let mut left = self.left.lock().unwrap();
                if *left == 0 {
                    let nap = Duration::from_millis(20);
                    left = self.freed.wait_timeout(left, nap).unwrap().0;
                }
                if *left > 0 {
                    *left -= 1;
                    return Some(Slot(self.clone()));
                }
            }
            if !still() {
                return None;
            }
        }
    }
}

/// One place in a decoder's budget. A decoded image holds it from before
/// its decode starts: while it is decoded, while it waits to be taken, and
/// for as long as the reader keeps the slot beside the image it shows.
/// Dropping the slot frees the place.
pub struct Slot(Arc<Budget>);

impl Drop for Slot {
    fn drop(&mut self) {
        *self.0.left.lock().unwrap() += 1;
        self.0.freed.notify_all();
    }
}

/// A decoded image, and its place in the budget if the decoder has one.
pub struct Decoded<T> {
    pub image: T,
    pub slot: Option<Slot>,
}

/// One answer: the key, and the image unless the bytes could not be read.
type Answer<K, T> = (K, Option<Decoded<T>>);

struct Desk<K, T> {
    wanted: HashSet<K>,
    done: Vec<Answer<K, T>>,
}

struct Shared<K, T> {
    desk: Mutex<Desk<K, T>>,
    budget: Option<Arc<Budget>>,
    finished: AtomicUsize,
}

impl<K: Eq + Hash, T> Shared<K, T> {
    fn wants(&self, key: &K) -> bool {
        self.desk.lock().unwrap().wanted.contains(key)
    }
}

/// A queue of images to decode, each under a key. Ask, then `take` what is
/// done from the UI thread. `T` is what a decoded image is: pixels in the
/// reader.
///
/// A key that is forgotten is never delivered. If it is forgotten before
/// its turn it is not decoded; if it is forgotten while it is decoded, or
/// while its image waits to be taken, the image is dropped at once.
///
/// A decoder with a budget keeps at most that many decoded images alive,
/// counting the one being decoded, those waiting to be taken, and those
/// whose `Slot` the reader still holds. The worker waits for a place before
/// it decodes.
pub struct Decoder<K, T = Pixels> {
    jobs: mpsc::Sender<Job<K>>,
    shared: Arc<Shared<K, T>>,
    asked: Cell<usize>,
}

impl<K: Clone + Eq + Hash + Send + 'static> Decoder<K> {
    /// A decoder of pixels with no budget.
    pub fn new() -> Self {
        Self::with(decode, None)
    }

    /// A decoder of pixels that keeps at most `most` decoded images alive.
    pub fn bounded(most: usize) -> Self {
        Self::with(decode, Some(most))
    }
}

impl<K: Clone + Eq + Hash + Send + 'static, T: Send + 'static> Decoder<K, T> {
    /// A decoder that makes its images with `decode`, with a budget of
    /// `most` images if one is given.
    pub fn with(
        decode: impl Fn(&[u8], Option<u32>) -> Option<T> + Send + 'static,
        most: Option<usize>,
    ) -> Self {
        let (jobs, queue) = mpsc::channel::<Job<K>>();
        let budget = most.map(|most| Budget {
            left: Mutex::new(most),
            freed: Condvar::new(),
        });
        let shared = Arc::new(Shared {
            desk: Mutex::new(Desk {
                wanted: HashSet::new(),
                done: vec![],
            }),
            budget: budget.map(Arc::new),
            finished: AtomicUsize::new(0),
        });
        let worker = shared.clone();
        std::thread::spawn(move || {
            for job in queue {
                Self::work(&worker, &decode, job);
                worker.finished.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self {
            jobs,
            shared,
            asked: Cell::new(0),
        }
    }

    /// One job, on the worker thread: take a place, decode, and publish
    /// the image only if it is still wanted.
    fn work(shared: &Shared<K, T>, decode: &impl Fn(&[u8], Option<u32>) -> Option<T>, job: Job<K>) {
        if !shared.wants(&job.key) {
            return;
        }
        let slot = match &shared.budget {
            None => None,
            Some(budget) => match budget.take(|| shared.wants(&job.key)) {
                None => return,
                slot => slot,
            },
        };
        // Forgotten while it waited for a place: the place goes back.
        if !shared.wants(&job.key) {
            return;
        }
        let image = decode(&job.bytes, job.widest);
        let answer = (job.key, image.map(|image| Decoded { image, slot }));
        let mut desk = shared.desk.lock().unwrap();
        let unwanted = match desk.wanted.contains(&answer.0) {
            true => {
                desk.done.push(answer);
                None
            }
            false => Some(answer),
        };
        // An image forgotten while it was decoded is dropped here, outside
        // the lock, and never waits among the answers.
        drop(desk);
        drop(unwanted);
    }

    pub fn ask(&self, key: K, bytes: Artwork, widest: Option<u32>) {
        self.shared.desk.lock().unwrap().wanted.insert(key.clone());
        let job = Job { key, bytes, widest };
        if self.jobs.send(job).is_ok() {
            self.asked.set(self.asked.get() + 1);
        }
    }

    pub fn forget(&self, key: &K) {
        let mut desk = self.shared.desk.lock().unwrap();
        desk.wanted.remove(key);
        let (gone, kept) = std::mem::take(&mut desk.done)
            .into_iter()
            .partition(|(done, _)| done == key);
        desk.done = kept;
        drop(desk);
        let _: Vec<Answer<K, T>> = gone;
    }

    pub fn forget_all(&self) {
        let mut desk = self.shared.desk.lock().unwrap();
        desk.wanted.clear();
        let gone = std::mem::take(&mut desk.done);
        drop(desk);
        drop(gone);
    }

    /// What finished since the last call. An image is `None` when the bytes
    /// could not be decoded.
    pub fn take(&self) -> Vec<Answer<K, T>> {
        let mut desk = self.shared.desk.lock().unwrap();
        let ready = std::mem::take(&mut desk.done);
        for (key, _) in &ready {
            desk.wanted.remove(key);
        }
        ready
    }

    /// True while an answer is still to come.
    pub fn busy(&self) -> bool {
        self.asked.get() > self.shared.finished.load(Ordering::SeqCst)
            || !self.shared.desk.lock().unwrap().done.is_empty()
    }
}

impl<K, T> Drop for Decoder<K, T> {
    /// A worker that waits for a place stops waiting: nothing is wanted.
    fn drop(&mut self) {
        let mut desk = self.shared.desk.lock().unwrap();
        desk.wanted.clear();
        let gone = std::mem::take(&mut desk.done);
        drop(desk);
        drop(gone);
    }
}

#[cfg(test)]
#[path = "decode_tests.rs"]
mod budget_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn png(width: u32, height: u32, alpha: bool) -> Artwork {
        let mut bytes = Cursor::new(vec![]);
        let image = match alpha {
            true => DynamicImage::new_rgba8(width, height),
            false => DynamicImage::new_rgb8(width, height),
        };
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner().into()
    }

    fn wait<K: Clone + Eq + Hash + Send + 'static>(decoder: &Decoder<K>) -> Vec<(K, bool)> {
        let start = Instant::now();
        let mut all = vec![];
        while decoder.busy() && start.elapsed() < Duration::from_secs(10) {
            all.extend(decoder.take().into_iter().map(|(k, p)| (k, p.is_some())));
            std::thread::sleep(Duration::from_millis(2));
        }
        all
    }

    #[test]
    fn a_page_keeps_its_size_and_a_cover_is_scaled_to_its_tile() {
        let page = decode(&png(40, 60, false), None).unwrap();
        assert_eq!((page.width(), page.height()), (40, 60));
        let cover = decode(&png(40, 60, true), Some(20)).unwrap();
        assert_eq!((cover.width(), cover.height()), (20, 30));
        let small = decode(&png(40, 60, false), Some(100)).unwrap();
        assert_eq!((small.width(), small.height()), (40, 60));
        assert!(decode(b"not an image", None).is_none());
    }

    #[test]
    fn a_forgotten_key_is_never_delivered() {
        let decoder = Decoder::new();
        decoder.ask(1, png(4, 4, false), None);
        decoder.ask(2, png(4, 4, false), None);
        decoder.forget(&2);
        decoder.ask(3, Arc::from(&b"broken"[..]), None);
        assert_eq!(wait(&decoder), vec![(1, true), (3, false)]);
        assert!(!decoder.busy());
    }
}
