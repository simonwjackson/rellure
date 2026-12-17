//! Opens files that a mirror request may serve, without following links.
//!
//! A catalog path is trusted only as a name. The file is opened one
//! component at a time from `/`, through every component of the canonical
//! root and then below it, with `O_NOFOLLOW` at every step. A symbolic link
//! placed anywhere after the root was resolved, in the root, above it,
//! beside it or below it, is refused instead of followed. The caller reads
//! the metadata and the bytes from the one handle this returns.
use std::ffi::CString;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

/// One open regular file and the metadata read from that same handle.
pub struct Opened {
    pub file: File,
    pub metadata: Metadata,
}

/// The configured library roots in canonical form.
pub struct Roots {
    configured: Vec<PathBuf>,
    canonical: Mutex<Vec<PathBuf>>,
}

impl Roots {
    pub fn new(configured: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            configured: configured.into_iter().collect(),
            canonical: Mutex::default(),
        }
    }

    /// Open `source` if it is a regular file beneath a configured root.
    /// A root that was unavailable before is resolved again on a miss.
    pub fn open(&self, source: &Path) -> io::Result<Opened> {
        if let Some(opened) = self.open_cached(source) {
            return opened;
        }
        let resolved: Vec<PathBuf> = self
            .configured
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .filter(|root| root.is_dir())
            .collect();
        *self.canonical.lock().unwrap() = resolved;
        self.open_cached(source).unwrap_or_else(|| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "source is outside every library root",
            ))
        })
    }

    fn open_cached(&self, source: &Path) -> Option<io::Result<Opened>> {
        let root = self
            .canonical
            .lock()
            .unwrap()
            .iter()
            .find(|root| source.starts_with(root))
            .cloned()?;
        Some(open_beneath(&root, source.strip_prefix(&root).ok()?))
    }
}

/// Open `relative` beneath `root` as a regular file. Every component must be
/// a plain name; no component may be a symbolic link.
pub fn open_beneath(root: &Path, relative: &Path) -> io::Result<Opened> {
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => names.push(
                CString::new(name.as_bytes())
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
            ),
            _ => return Err(io::Error::from(io::ErrorKind::InvalidInput)),
        }
    }
    let Some((last, parents)) = names.split_last() else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let mut directory = open_root(root)?;
    for name in parents {
        directory = open_at(&directory, name, libc::O_DIRECTORY)?;
    }
    // O_NONBLOCK keeps a FIFO from blocking the open; it is cleared below.
    let fd = open_at(&directory, last, libc::O_NONBLOCK | libc::O_NOCTTY)?;
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    clear_nonblocking(&file)?;
    Ok(Opened { file, metadata })
}

/// Walk the canonical, absolute `root` from `/` without following a link.
/// The root was canonical when resolved, so any link on the way now was
/// placed since, and the walk refuses it. Folders above the root need only
/// search permission.
fn open_root(root: &Path) -> io::Result<OwnedFd> {
    let mut components = root.components();
    if components.next() != Some(Component::RootDir) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    // SAFETY: a valid NUL-terminated literal for the whole call.
    let fd = unsafe { libc::open(c"/".as_ptr(), WALK | libc::O_CLOEXEC) };
    let mut directory = owned(fd)?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        };
        let name = CString::new(name.as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        directory = open_at(&directory, &name, WALK)?;
    }
    Ok(directory)
}

/// Flags for a folder that is only walked through, never read.
#[cfg(target_os = "linux")]
const WALK: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;
#[cfg(not(target_os = "linux"))]
const WALK: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY;

fn open_at(directory: &OwnedFd, name: &CString, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: `directory` is an open descriptor and `name` a valid
    // NUL-terminated string for the whole call.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | flags,
        )
    };
    owned(fd)
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel just returned this descriptor and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn clear_nonblocking(file: &File) -> io::Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: `fd` stays open for both calls; F_GETFL and F_SETFL take ints.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
