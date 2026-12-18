//! Scenes of a batch of files on its way into the library, for the rig and
//! for proof: `adding` (seven of twelve on their way), `added` (eleven of
//! twelve kept, one book with DRM) and `addedmany` (37 skipped, so the
//! panel counts the rest), and `dropping` (files held over the window).
use crate::{AddingView, Reader, Skipped};
use slint::{ModelRc, VecModel};

/// True when `name` is one of these scenes, now shown.
pub fn scene(reader: &Reader, name: &str) -> bool {
    let view = match name {
        "adding" => AddingView {
            shown: true,
            done: false,
            count: 7,
            total: 12,
            file: "Vesper.epub".into(),
            skips: ModelRc::default(),
        },
        "added" => done(12, 11, &[("Kestrel Hill.epub", DRM)]),
        "addedmany" => {
            let mut skips = vec![("Kestrel Hill.epub", DRM); 3];
            skips.extend([("notes.txt", UNSUPPORTED); 34]);
            done(40, 3, &skips)
        }
        "dropping" => {
            reader.set_dropping(true);
            return true;
        }
        _ => return false,
    };
    reader.set_adding(view);
    true
}

const DRM: &str = "This book has DRM, so Rellure can't open it.";
const UNSUPPORTED: &str = "Rellure reads CBZ, CBR, PDF and EPUB files only.";

fn done(total: i32, kept: i32, skipped: &[(&str, &str)]) -> AddingView {
    let skips: Vec<Skipped> = skipped
        .iter()
        .map(|(name, reason)| Skipped {
            name: (*name).into(),
            reason: (*reason).into(),
        })
        .collect();
    AddingView {
        shown: true,
        done: true,
        count: kept,
        total,
        file: Default::default(),
        skips: ModelRc::new(VecModel::from(skips)),
    }
}
