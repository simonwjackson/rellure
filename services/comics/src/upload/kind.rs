//! What an uploaded file is, judged by its contents, never by its name.
use crate::epub::classify::{classify_epub, EpubClassification, EpubFailureCategory};
use comics_rpc::upload::UploadSkip;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// A file the library can read, and the extension it is stored under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cbz,
    Cbr,
    Cb7,
    Pdf,
    Epub,
}

impl Kind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Cbz => "cbz",
            Self::Cbr => "cbr",
            Self::Cb7 => "cb7",
            Self::Pdf => "pdf",
            Self::Epub => "epub",
        }
    }

    /// EPUBs go to the first EPUB root; everything else to the comics root.
    pub fn is_book(self) -> bool {
        self == Self::Epub
    }
}

const ZIP: &[u8] = b"PK\x03\x04";
const RAR: &[u8] = b"Rar!\x1a\x07";
const SEVEN_ZIP: &[u8] = b"7z\xbc\xaf\x27\x1c";
const PDF: &[u8] = b"%PDF-";
const EPUB_MIMETYPE: &[u8] = b"application/epub+zip";
const PAGE_EXTENSIONS: [&str; 8] = ["jpg", "jpeg", "png", "webp", "gif", "avif", "bmp", "jxl"];

/// Blocking: opens the file and, for archives, reads their entry lists.
pub fn classify(path: &Path) -> Result<Kind, UploadSkip> {
    let mut head = [0u8; 8];
    let read = File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .map_err(|_| UploadSkip::Failed)?;
    let head = &head[..read];
    if head.starts_with(PDF) {
        Ok(Kind::Pdf)
    } else if head.starts_with(ZIP) {
        zip(path)
    } else if head.starts_with(RAR) {
        pages(path).map(|()| Kind::Cbr)
    } else if head.starts_with(SEVEN_ZIP) {
        pages(path).map(|()| Kind::Cb7)
    } else {
        Err(UploadSkip::Unsupported)
    }
}

fn zip(path: &Path) -> Result<Kind, UploadSkip> {
    let file = File::open(path).map_err(|_| UploadSkip::Failed)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| UploadSkip::Damaged)?;
    if let Ok(mut entry) = archive.by_name("mimetype") {
        let mut kind = Vec::new();
        let _ = (&mut entry).take(64).read_to_end(&mut kind);
        if kind.trim_ascii() == EPUB_MIMETYPE {
            return epub(path);
        }
    }
    if archive.file_names().any(is_page) {
        Ok(Kind::Cbz)
    } else {
        Err(UploadSkip::Unsupported)
    }
}

fn epub(path: &Path) -> Result<Kind, UploadSkip> {
    match classify_epub(path) {
        EpubClassification::Accepted(_) => Ok(Kind::Epub),
        EpubClassification::Rejected(failure) if failure.category == EpubFailureCategory::Drm => {
            Err(UploadSkip::Drm)
        }
        EpubClassification::Rejected(_) => Err(UploadSkip::Damaged),
    }
}

/// A RAR or 7z archive with at least one page image.
fn pages(path: &Path) -> Result<(), UploadSkip> {
    let file = File::open(path).map_err(|_| UploadSkip::Failed)?;
    let names = compress_tools::list_archive_files(file).map_err(|_| UploadSkip::Damaged)?;
    match names.iter().any(|name| is_page(name)) {
        true => Ok(()),
        false => Err(UploadSkip::Unsupported),
    }
}

fn is_page(name: &str) -> bool {
    if name.ends_with('/') || name.starts_with("__MACOSX/") {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            PAGE_EXTENSIONS
                .iter()
                .any(|page| page.eq_ignore_ascii_case(extension))
        })
}
