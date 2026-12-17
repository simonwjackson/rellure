//! Motion the clock can check: how the readers open and close.
use super::*;

fn both() -> Bench {
    let seed = book_seed(comic_seed(6, 3, 1..=6), &[1]);
    bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())))
}

/// Reduced motion: a structural move takes 0 ms (DIRECTION.md).
#[test]
fn reduced_motion_opens_and_closes_the_readers_at_once() {
    let bench = both();
    bench.reader.set_reduce(true);
    bench.reader.invoke_open_front();
    clock(16);
    assert_eq!(bench.reader.get_comic_t(), 1., "the comic opens at once");
    bench.key(Key::Escape);
    clock(16);
    assert_eq!(bench.reader.get_comic_t(), 0., "the comic closes at once");
    bench.reader.invoke_open_book(0);
    clock(16);
    assert_eq!(bench.reader.get_book_t(), 1., "the book opens at once");
    bench.key(Key::Escape);
    clock(16);
    assert_eq!(bench.reader.get_book_t(), 0., "the book closes at once");
}

/// With motion, the readers still take 400 ms to open and to close.
#[test]
fn the_readers_open_and_close_in_400_ms() {
    let bench = both();
    bench.reader.invoke_open_front();
    clock(380);
    let nearly = bench.reader.get_comic_t();
    assert!(
        nearly > 0.9 && nearly < 1.,
        "nearly open at 380 ms: {nearly}"
    );
    clock(30);
    assert_eq!(bench.reader.get_comic_t(), 1.);
    bench.key(Key::Escape);
    clock(380);
    assert!(bench.reader.get_comic_t() > 0., "still closing at 380 ms");
    clock(30);
    assert_eq!(bench.reader.get_comic_t(), 0.);
    bench.reader.invoke_open_book(0);
    clock(380);
    let nearly = bench.reader.get_book_t();
    assert!(
        nearly > 0.9 && nearly < 1.,
        "nearly open at 380 ms: {nearly}"
    );
    clock(30);
    assert_eq!(bench.reader.get_book_t(), 1.);
    bench.key(Key::Escape);
    clock(410);
    assert_eq!(bench.reader.get_book_t(), 0.);
}
