//! A batch of files on its way into the library, as plain state, and the
//! words for what became of each. Pure but for `expand`, which reads
//! folders.
use reader_library::{Added, Failure, Skip};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Names a file in a chosen folder must end in to be sent. Files chosen
/// one by one are always sent: the library judges them by their contents.
const BOOK_EXTENSIONS: [&str; 8] = ["cbz", "cbr", "cb7", "pdf", "epub", "zip", "rar", "7z"];
/// The most files one choice adds, so a folder chosen by mistake (a whole
/// home folder) cannot queue forever.
pub const MOST: usize = 10_000;

/// The files to send for what was chosen or dropped: files as they are,
/// and, in folders at any depth, the files whose names look like comics or
/// books, in name order. Hidden files and folders are skipped. Blocking.
pub fn expand(chosen: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in chosen {
        if path.is_dir() {
            walk(path, &mut files);
        } else {
            files.push(path.clone());
        }
        if files.len() >= MOST {
            break;
        }
    }
    files.truncate(MOST);
    files
}

fn walk(folder: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| Some(e.ok()?.path())).collect();
    paths.sort();
    for path in paths {
        if files.len() >= MOST {
            return;
        }
        let hidden = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'));
        if hidden {
            continue;
        }
        if path.is_dir() {
            walk(&path, files);
        } else if looks_like_a_book(&path) {
            files.push(path);
        }
    }
}

fn looks_like_a_book(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|e| BOOK_EXTENSIONS.contains(&e.as_str()))
}

/// What the panel says about a file the library did not keep.
pub fn skip_reason(skip: Skip) -> &'static str {
    match skip {
        Skip::Unsupported => "Rellure reads CBZ, CBR, PDF and EPUB files only.",
        Skip::Duplicate => "Already in your library.",
        Skip::Drm => "This book has DRM, so Rellure can't open it.",
        Skip::Damaged => "Rellure can't open this file. It may be damaged.",
        Skip::TooLarge => "This file is larger than 4 GB.",
        Skip::NoSpace => "Your library is out of space.",
        Skip::Failed => "Rellure couldn't add this file.",
    }
}

/// What the panel says about a file that got no verdict.
pub fn failure_reason(failure: &Failure) -> &'static str {
    match failure {
        Failure::Unreachable { .. } => "Rellure couldn't reach your library.",
        Failure::NotJoined => "This device isn't connected to a library yet.",
        Failure::NotOnDevice | Failure::NotFound | Failure::Unavailable => {
            "Rellure couldn't read this file."
        }
    }
}

/// The batch: files still to send, the one on its way, and what came of
/// the rest. Files added while it runs join the end.
#[derive(Debug, Default, PartialEq)]
pub struct Batch {
    queue: VecDeque<PathBuf>,
    current: Option<PathBuf>,
    /// Every file this batch has taken.
    pub total: usize,
    /// Files with a verdict or a failure.
    pub answered: usize,
    pub kept: usize,
    /// Each file not kept: its name and why, in words.
    pub skipped: Vec<(String, String)>,
}

impl Batch {
    /// Take more files. A finished batch starts over.
    pub fn take(&mut self, files: Vec<PathBuf>) {
        if self.done() {
            *self = Self::default();
        }
        self.total += files.len();
        self.queue.extend(files);
    }

    /// The next file to send, now on its way. None while one is on its way
    /// or none is left.
    pub fn next(&mut self) -> Option<PathBuf> {
        if self.current.is_some() {
            return None;
        }
        self.current = self.queue.pop_front();
        self.current.clone()
    }

    pub fn current(&self) -> Option<&Path> {
        self.current.as_deref()
    }

    /// What became of the file on its way.
    pub fn answer(&mut self, result: Result<Added, Failure>) {
        let Some(path) = self.current.take() else {
            return;
        };
        self.answered += 1;
        let reason = match result {
            Ok(Added::Kept { .. }) => {
                self.kept += 1;
                return;
            }
            Ok(Added::Skipped(skip)) => skip_reason(skip),
            Err(failure) => failure_reason(&failure),
        };
        self.skipped.push((name(&path), reason.into()));
    }

    /// Send the file on its way again later, before the rest.
    pub fn again(&mut self) {
        if let Some(path) = self.current.take() {
            self.queue.push_front(path);
        }
    }

    /// Send nothing more. Files not sent leave the count.
    pub fn stop(&mut self) {
        self.current = None;
        self.queue.clear();
        self.total = self.answered;
    }

    pub fn done(&self) -> bool {
        self.current.is_none() && self.queue.is_empty()
    }

    /// The count the panel shows: the file on its way while adding, the
    /// files kept once done.
    pub fn count(&self) -> usize {
        match self.done() {
            true => self.kept,
            false => self.answered + 1,
        }
    }
}

/// A file's name as the panel shows it.
pub fn name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod tests;
