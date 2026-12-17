//! Startup check that the cache folder stays apart from the trees it must
//! never write into or expose: every library root and the served web folder.
//!
//! The server writes pages, catalogs and verified mirror copies under the
//! cache. A cache inside a library root would turn copies into originals; a
//! library root inside the cache would let cache writes change originals; a
//! cache inside the web folder would serve private state over HTTP.
//!
//! Each path is resolved before anything is written: a relative path against
//! the working folder, and symbolic links through its deepest existing
//! ancestor, so a path that does not exist yet is judged by where it will be
//! created. After the cache folder is created it is resolved and checked
//! again, so a link placed in the meantime is found.
use anyhow::{bail, Context, Result};
use std::path::{Component, Path, PathBuf};

/// Check the cache against `roots` and `web`, create it, and return its
/// canonical path. Nothing is written when the planned cache overlaps.
pub fn prepare(cache: &Path, roots: &[&Path], web: &Path) -> Result<PathBuf> {
    let mut protected = Vec::new();
    for root in roots {
        protected.push(("library root", *root, resolve(root)?));
    }
    protected.push(("web folder", web, resolve(web)?));

    let planned = resolve(cache)?;
    check(cache, &planned, &protected)?;
    std::fs::create_dir_all(&planned)
        .with_context(|| format!("create cache folder {}", planned.display()))?;
    let actual = planned
        .canonicalize()
        .with_context(|| format!("open cache folder {}", planned.display()))?;
    check(cache, &actual, &protected)?;
    Ok(actual)
}

fn check(cache: &Path, resolved: &Path, protected: &[(&str, &Path, PathBuf)]) -> Result<()> {
    for (what, configured, tree) in protected {
        if resolved.starts_with(tree) || tree.starts_with(resolved) {
            bail!(
                "cache folder {} ({}) overlaps {what} {} ({})",
                cache.display(),
                resolved.display(),
                configured.display(),
                tree.display()
            );
        }
    }
    Ok(())
}

/// The absolute path `path` names now or will name once created: the
/// canonical form of its deepest existing ancestor, then the rest of it.
pub fn resolve(path: &Path) -> Result<PathBuf> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("resolve {}", path.display()))?;
    for ancestor in absolute.ancestors() {
        let Ok(base) = ancestor.canonicalize() else {
            continue;
        };
        let rest = absolute.strip_prefix(ancestor)?;
        return append(base, rest, path);
    }
    bail!("resolve {}: no ancestor exists", path.display())
}

/// Append the components after the deepest existing ancestor. A folder that
/// does not exist yet will be created as a real folder, so `..` after it is
/// resolved by name. A name that exists (reached again through `..`) is
/// resolved through its links; one that cannot be resolved is a dangling
/// link and is refused.
fn append(mut base: PathBuf, rest: &Path, path: &Path) -> Result<PathBuf> {
    for component in rest.components() {
        match component {
            Component::Normal(name) => {
                base.push(name);
                if std::fs::symlink_metadata(&base).is_ok() {
                    base = base.canonicalize().with_context(|| {
                        format!(
                            "{} passes through {}, which cannot be resolved",
                            path.display(),
                            base.display()
                        )
                    })?;
                }
            }
            Component::ParentDir => {
                base.pop();
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => {
                bail!("resolve {}: unexpected root", path.display())
            }
        }
    }
    Ok(base)
}

#[cfg(test)]
#[path = "cache_placement_tests.rs"]
mod tests;
