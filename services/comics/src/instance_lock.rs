use anyhow::{Context, Result};
use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::path::Path;

/// Holds an advisory lock for the lifetime of a server or standalone importer.
///
/// The lock file may remain after a crash, but the kernel lock cannot: a later
/// process can safely reuse it. This prevents an importer and a mutation-capable
/// server from opening the same ProseQL files concurrently.
pub struct InstanceLock {
    _file: File,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._file);
    }
}

impl InstanceLock {
    pub fn acquire(cache_root: &Path) -> Result<Self> {
        std::fs::create_dir_all(cache_root)?;
        let path = cache_root.join("instance.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("open instance lock {}", path.display()))?;
        file.try_lock_exclusive().with_context(|| {
            format!(
                "another comics server or state importer owns {}",
                path.display()
            )
        })?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_a_second_server_or_importer() {
        let root = std::env::temp_dir().join(format!(
            "comics-instance-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = InstanceLock::acquire(&root).unwrap();
        let error = InstanceLock::acquire(&root).err().unwrap();
        assert!(error.to_string().contains("another comics server"));
        drop(first);
        InstanceLock::acquire(&root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
