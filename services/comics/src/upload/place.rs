//! Where an uploaded file lands: its name, its folder, and whether the
//! library already holds the same bytes.
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

/// The longest stem kept from an asked name, in characters.
const LONGEST_STEM: usize = 180;
/// Names tried before giving up on a crowded folder.
const ATTEMPTS: u32 = 1000;

/// The asker's file name without its folders, its extension, control
/// characters or leading dots (the scanner skips hidden files).
pub fn stem(asked: &str) -> String {
    let name = asked.rsplit(['/', '\\']).next().unwrap_or(asked);
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let clean: String = stem
        .chars()
        .filter(|c| !c.is_control())
        .take(LONGEST_STEM)
        .collect();
    let clean = clean.trim().trim_start_matches('.').trim();
    match clean.is_empty() {
        true => "Untitled".into(),
        false => clean.into(),
    }
}

/// True when a file under `roots` has `size` bytes and this BLAKE3 digest.
/// Only files of the same size are read. Blocking.
pub fn duplicate(roots: &[PathBuf], size: u64, digest: &blake3::Hash) -> io::Result<bool> {
    for root in roots {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if hidden || !entry.file_type().is_file() {
                continue;
            }
            if entry.metadata().map(|m| m.len()).ok() != Some(size) {
                continue;
            }
            let mut hasher = blake3::Hasher::new();
            if hasher.update_reader(File::open(entry.path())?).is_ok()
                && hasher.finalize() == *digest
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Move `part` into `folder` as `stem.extension`, or `stem (2).extension`
/// and so on when that name is taken. Never replaces a file. Returns the
/// stored name. Blocking.
pub fn persist(
    mut part: NamedTempFile,
    folder: &Path,
    stem: &str,
    extension: &str,
) -> io::Result<String> {
    if part.path().parent() != Some(folder) {
        part = moved(part, folder)?;
    }
    // A part file is private while it is written; a kept file is read like
    // any other file in the library.
    use std::os::unix::fs::PermissionsExt;
    part.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))?;
    part.as_file().sync_all()?;
    for attempt in 1..=ATTEMPTS {
        let name = match attempt {
            1 => format!("{stem}.{extension}"),
            n => format!("{stem} ({n}).{extension}"),
        };
        match part.persist_noclobber(folder.join(&name)) {
            Ok(_) => {
                File::open(folder)?.sync_all()?;
                return Ok(name);
            }
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => part = error.file,
            Err(error) => return Err(error.error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// The same bytes as a hidden part file in `folder`, which may be on
/// another file system.
fn moved(part: NamedTempFile, folder: &Path) -> io::Result<NamedTempFile> {
    let target = super::part_in(folder)?;
    io::copy(&mut File::open(part.path())?, &mut target.as_file())?;
    target.as_file().sync_all()?;
    Ok(target)
}
