//! Seed data for the preview library. Pages, covers and book text come
//! from the rig's bundle folder at run time, or are drawn and written here
//! by rule. None of it is in the repository.
use super::found::{Found, FOUND};
use super::prose::{self, written};
use super::Result;
use image::{DynamicImage, ImageFormat, ImageReader, Rgb, RgbImage};
use reader_library::{
    Artwork, Item, Kind, Page, Panel, Panels, Place, Preferences, Progress, Seed,
};
use std::{fs, io::Cursor, path::Path};

/// The three comics of the bundle: letter, title, issue.
const COMICS: [(&str, &str, &str); 3] = [
    ("a", "Moth and Lantern", "Issue 88"),
    ("b", "Kelp x Moth and Lantern", "Midnight Post, issue 4"),
    ("c", "Orchard: Journeys", "Issue 12"),
];
const BUNDLE_PAGES: u32 = 6;

/// What a scene starts from: the saved page of the second comic, the
/// chapter the first book is open on (from 0) if it is started, and the
/// text settings kept on the device.
#[derive(Default)]
pub struct Start {
    pub comic_page: u32,
    pub book_chapter: Option<usize>,
    pub preferences: Preferences,
}

fn comic_at(page: u32) -> Progress {
    match page > 1 {
        true => Progress::Synced(Place::Comic { page }),
        false => Progress::Unread,
    }
}

/// One page of the bundle: its bytes, its size, and what detection found.
struct Sheet {
    bytes: Artwork,
    width: u32,
    height: u32,
    panels: Panels,
}

/// The eighteen pages of the bundle, comic by comic.
fn sheets(dir: &Path) -> Result<Vec<Sheet>> {
    let mut sheets = vec![];
    for (comic, (id, ..)) in COMICS.iter().enumerate() {
        for (n, found) in FOUND[comic].iter().enumerate() {
            let bytes: Artwork = fs::read(dir.join(format!("{id}{}.jpg", n + 1)))?.into();
            let reader = ImageReader::new(Cursor::new(&bytes[..])).with_guessed_format()?;
            let (width, height) = reader.into_dimensions()?;
            let panel = |[x, y, w, h]: &[f32; 4]| Panel {
                x: *x,
                y: *y,
                w: *w,
                h: *h,
            };
            let panels = match found {
                Found::Cover => Panels::Trusted(vec![panel(&[0., 0., 1., 1.])]),
                Found::Untrusted => Panels::NotTrusted,
                Found::Panels(boxes) => Panels::Trusted(boxes.iter().map(panel).collect()),
            };
            sheets.push(Sheet {
                bytes,
                width,
                height,
                panels,
            });
        }
    }
    Ok(sheets)
}

/// Give the comic `id` these pages: a manifest, and each page's bytes.
fn fill<'a>(seed: &mut Seed, id: &str, sheets: impl Iterator<Item = &'a Sheet>) {
    let mut manifest = vec![];
    for (i, sheet) in sheets.enumerate() {
        let number = i as u32 + 1;
        manifest.push(Page {
            number,
            width: sheet.width,
            height: sheet.height,
            panels: sheet.panels.clone(),
        });
        seed.pages.insert((id.into(), number), sheet.bytes.clone());
    }
    seed.manifests.insert(id.into(), manifest);
}

/// The library the prototype showed: three comics, the second one part
/// read, and the books the reader service has published. The first book
/// has its own text; the others have chapters written by rule.
pub fn bundle(dir: &Path, start: &Start) -> Result<Seed> {
    Ok(bundle_and_sheets(dir, start)?.0)
}

fn bundle_and_sheets(dir: &Path, start: &Start) -> Result<(Seed, Vec<Sheet>)> {
    let mut seed = Seed {
        preferences: start.preferences,
        ..Default::default()
    };
    let page = start.comic_page;
    let sheets = sheets(dir)?;
    for (comic, (id, title, issue)) in COMICS.into_iter().enumerate() {
        let pages = &sheets[comic * BUNDLE_PAGES as usize..][..BUNDLE_PAGES as usize];
        fill(&mut seed, id, pages.iter());
        // The first page is the cover, at full size, as the prototype drew it.
        let cover = pages[0].bytes.clone();
        seed.catalog.items.push(Item {
            id: id.into(),
            content: String::new(),
            title: title.into(),
            kind: Kind::Comic {
                issue: issue.into(),
                pages: BUNDLE_PAGES,
            },
            cover: Some(cover),
            progress: comic_at(if id == "b" { page } else { 1 }),
            kept: id == "a",
        });
    }
    let books: Vec<(String, bool)> = serde_json::from_slice(&fs::read(dir.join("books.json"))?)?;
    for (i, (title, art)) in books.into_iter().enumerate() {
        let id = format!("k{:02}", i + 1);
        let cover = match art {
            true => Some(fs::read(dir.join(format!("{id}.jpg")))?.into()),
            false => None,
        };
        let text = match i {
            0 => prose::real(dir)?,
            _ => vec![
                written("The First Part", 12, i as u64),
                written("The Middle", 18, i as u64 + 100),
                written("The End", 9, i as u64 + 200),
            ],
        };
        let progress = match start.book_chapter.filter(|_| i == 0) {
            Some(chapter) => Progress::Synced(Place::Book {
                chapter: format!("c{}", chapter + 1),
                chapter_share: 0.,
                book_share: chapter as f32 / text.len() as f32,
            }),
            None => Progress::Unread,
        };
        prose::shelve(&mut seed, &id, text);
        seed.catalog.items.push(Item {
            id,
            content: String::new(),
            title,
            kind: Kind::Book { authors: vec![] },
            cover,
            progress,
            kept: false,
        });
    }
    Ok((seed, sheets))
}

/// The bundle as a device holds it with no server: the second comic has
/// its first three pages only, the third comic has no content at all, the
/// first book lacks its third chapter, and the second book has no text.
pub fn offline(dir: &Path, start: &Start) -> Result<Seed> {
    let mut seed = bundle(dir, start)?;
    seed.manifests.remove("c");
    seed.pages.retain(|(id, number), _| match id.as_str() {
        "b" => *number <= 3,
        "c" => false,
        _ => true,
    });
    seed.contents.remove("k02");
    // Narration needs the server.
    seed.narrations.clear();
    seed.chapters.retain(|(id, key), _| match id.as_str() {
        "k01" => key != "c3",
        "k02" => false,
        _ => true,
    });
    Ok(seed)
}

const WORDS: [&str; 24] = [
    "Atlas",
    "Harbour",
    "Signal",
    "Meridian",
    "Lantern",
    "Orchard",
    "Quarry",
    "Tidewater",
    "Vesper",
    "Copper",
    "Halcyon",
    "Juniper",
    "Kestrel",
    "Marrow",
    "Nimbus",
    "Obsidian",
    "Pilgrim",
    "Saffron",
    "Thistle",
    "Umbra",
    "Wren",
    "Yarrow",
    "Zephyr",
    "Ember",
];

fn word(n: usize) -> &'static str {
    WORDS[n % WORDS.len()]
}

/// A library of `count` items written by rule: three comics to two books,
/// every ninth with no cover art, every eleventh with a long title, and two
/// of them part read.
pub fn generated(count: usize) -> Seed {
    let mut seed = Seed::default();
    for n in 0..count {
        let long = match n % 11 == 10 {
            true => " and the Uncommonly Long Subtitle That Goes On",
            false => "",
        };
        let (kind, title, progress) = if n % 5 < 3 {
            let kind = Kind::Comic {
                issue: format!("Issue {}", n % 37 + 1),
                pages: 24,
            };
            let title = format!("{} {}{long}", word(n), word(n * 7 + 3));
            (kind, title, comic_at(if n == 2 { 14 } else { 1 }))
        } else {
            let kind = Kind::Book {
                authors: vec![format!("{} {}", word(n + 5), word(n * 3 + 1))],
            };
            let title = format!("The {} of {}{long}", word(n), word(n * 5 + 2));
            (kind, title, book_at(if n == 3 { 0.42 } else { 0. }))
        };
        seed.catalog.items.push(Item {
            id: format!("g{n:03}"),
            content: String::new(),
            title,
            kind,
            cover: (n % 9 != 8).then(|| cover(n)),
            progress,
            kept: n % 13 == 0,
        });
    }
    seed
}

pub fn book_at(share: f32) -> Progress {
    match share > 0. {
        true => Progress::Synced(Place::Book {
            chapter: "c1".into(),
            chapter_share: share,
            book_share: share,
        }),
        false => Progress::Unread,
    }
}

/// The bundle, with items in front that strain the reader: a comic of forty
/// pages whose title is one long unbroken word, a book with a long title
/// (both with no cover art and part read, so the deck shows them first), a
/// book of one chapter, and a book of sixty.
pub fn stress(dir: &Path, start: &Start) -> Result<Seed> {
    let (mut seed, sheets) = bundle_and_sheets(dir, start)?;
    // Forty pages: the bundle's pages over and over, every fifth one not
    // analysed yet.
    fill(
        &mut seed,
        "long",
        (0..40).map(|n| &sheets[n % sheets.len()]),
    );
    for page in seed.manifests.get_mut("long").into_iter().flatten() {
        if page.number % 5 == 0 {
            page.panels = Panels::NotAnalysed;
        }
    }
    let long = Item {
        id: "long".into(),
        content: String::new(),
        title: "Rindfleischetikettierungsüberwachungsaufgabenübertragungsgesetz".into(),
        kind: Kind::Comic {
            issue: "Issue 1".into(),
            pages: 40,
        },
        cover: None,
        progress: comic_at(12),
        kept: false,
    };
    // A chapter of one block, a chapter of four hundred, and a last one.
    let plain = Item {
        id: "plain".into(),
        content: String::new(),
        title: "A Book With No Cover Art and a Title Long Enough to Fill Its Tile".into(),
        kind: Kind::Book {
            authors: vec!["Ada Example".into(), "Bo Sample".into()],
        },
        cover: None,
        progress: Progress::Synced(Place::Book {
            chapter: "c2".into(),
            chapter_share: 0.42,
            book_share: 0.47,
        }),
        kept: false,
    };
    let chapters = vec![
        written("", 1, 11),
        written("Four Hundred Blocks", 400, 12),
        written("The Last Chapter", 20, 13),
    ];
    prose::shelve(&mut seed, "plain", chapters);
    let single = Item {
        id: "single".into(),
        content: String::new(),
        title: "A Book of One Chapter".into(),
        kind: Kind::Book {
            authors: vec!["Cy Sole".into()],
        },
        cover: Some(cover(7)),
        progress: Progress::Unread,
        kept: false,
    };
    prose::shelve(
        &mut seed,
        "single",
        vec![written("The Only Chapter", 30, 14)],
    );
    // More chapters than the Contents sheet can show at once.
    let sixty = Item {
        id: "sixty".into(),
        content: String::new(),
        title: "Sixty Chapters".into(),
        kind: Kind::Book {
            authors: vec!["Dee Many".into()],
        },
        cover: Some(cover(11)),
        progress: Progress::Synced(Place::Book {
            chapter: "c30".into(),
            chapter_share: 0.,
            book_share: 0.49,
        }),
        kept: false,
    };
    let chapter = |n: usize| {
        let title = format!("Chapter {}: {} {}", n + 1, word(n * 5), word(n * 7 + 2));
        written(&title, 6, 20 + n as u64)
    };
    prose::shelve(&mut seed, "sixty", (0..60).map(chapter).collect());
    seed.catalog
        .items
        .splice(0..0, [long, plain, single, sixty]);
    Ok(seed)
}

/// A drawn cover: a field of one colour with a pale band, different for
/// every `n`, small enough to encode three hundred of them at start.
pub fn cover(n: usize) -> Artwork {
    let (width, height) = (240, 368);
    let field = hue((n * 47 % 360) as f32, 0.55, 0.62);
    let band = hue((n * 47 % 360) as f32, 0.25, 0.9);
    let foot = hue((n * 47 % 360) as f32, 0.6, 0.38);
    let image = RgbImage::from_fn(width, height, |_, y| match y * 100 / height {
        58..=67 => band,
        82.. => foot,
        _ => field,
    });
    let mut bytes = Cursor::new(vec![]);
    let image = DynamicImage::ImageRgb8(image);
    image
        .write_to(&mut bytes, ImageFormat::Png)
        .expect("a PNG in memory");
    bytes.into_inner().into()
}

fn hue(degrees: f32, saturation: f32, value: f32) -> Rgb<u8> {
    let c = value * saturation;
    let x = c * (1. - ((degrees / 60.) % 2. - 1.).abs());
    let (r, g, b) = match degrees as u32 / 60 {
        0 => (c, x, 0.),
        1 => (x, c, 0.),
        2 => (0., c, x),
        3 => (0., x, c),
        4 => (x, 0., c),
        _ => (c, 0., x),
    };
    let byte = |part: f32| ((part + value - c) * 255.) as u8;
    Rgb([byte(r), byte(g), byte(b)])
}
