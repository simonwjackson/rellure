use anyhow::Result;
use serde::Serialize;
use std::path::Path;

/// Replace one JSON document atomically so a crash cannot expose a partial
/// file. Domain stores remain responsible for validating and swapping their
/// in-memory state only after this succeeds.
pub fn write_json_atomically<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(temporary, path)?;
    Ok(())
}
