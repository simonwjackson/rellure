//! The system's file chooser, through the XDG desktop portal, so the
//! Flatpak sandbox lets the reader read what the person chose. Blocking:
//! call it on its own thread.
use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
pub enum Pick {
    /// One or more files.
    Files,
    /// One folder; its comics and books are added.
    Folder,
}

/// What the person chose, or None when they closed the chooser or no
/// chooser could be shown.
pub fn pick(pick: Pick) -> Option<Vec<PathBuf>> {
    let dialog = rfd::FileDialog::new().set_title(match pick {
        Pick::Files => "Add comics or books",
        Pick::Folder => "Add a folder of comics or books",
    });
    match pick {
        Pick::Files => dialog
            .add_filter("Comics and books", &["cbz", "cbr", "cb7", "pdf", "epub"])
            .add_filter("All files", &["*"])
            .pick_files(),
        Pick::Folder => dialog.pick_folder().map(|folder| vec![folder]),
    }
}
