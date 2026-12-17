use crate::db::catalog::CatalogStore;
use crate::db::reader_state::{MetadataRecord, PositionRecord, ReaderStateDatabase};
use crate::metadata::BookMetadata;
use crate::model::Position;
use anyhow::{anyhow, Context, Result};
use indexmap::IndexMap;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyImportReport {
    pub metadata: usize,
    pub positions: usize,
    pub absent_book_ids: Vec<String>,
    pub already_imported: bool,
}

pub fn import_legacy_reader_state(
    cache_root: &Path,
    catalog: &CatalogStore,
    target: &ReaderStateDatabase,
) -> Result<LegacyImportReport> {
    if !target.is_empty()? {
        return Ok(LegacyImportReport {
            metadata: 0,
            positions: 0,
            absent_book_ids: vec![],
            already_imported: true,
        });
    }

    let metadata =
        read_optional::<HashMap<String, BookMetadata>>(&cache_root.join("metadata.json"))?;
    let positions = read_optional::<HashMap<String, Position>>(&cache_root.join("positions.json"))?;
    let present = catalog
        .books()?
        .into_iter()
        .map(|book| book.id)
        .collect::<HashSet<_>>();
    let mut absent = metadata
        .keys()
        .chain(positions.keys())
        .filter(|id| !present.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    absent.sort();
    absent.dedup();

    for (book_id, position) in &positions {
        if !present.contains(book_id) {
            continue;
        }
        let manifest = catalog
            .manifest(book_id)?
            .ok_or_else(|| anyhow!("cannot import position for '{book_id}' without a manifest"))?;
        let mappable = if position.pipeline_version == crate::ingest::PIPELINE_VERSION {
            manifest.pages.iter().any(|page| page.page == position.page)
        } else {
            manifest
                .pages
                .iter()
                .any(|page| page.source_page == position.page)
        };
        if !mappable {
            return Err(anyhow!(
                "position for '{book_id}' at page {} cannot map to its manifest",
                position.page
            ));
        }
    }

    let metadata_values = metadata
        .iter()
        .map(|(id, value)| {
            Ok((
                id.clone(),
                serde_json::to_value(MetadataRecord::from_metadata(id, value.clone()))?,
            ))
        })
        .collect::<Result<IndexMap<_, _>>>()?;
    let position_values = positions
        .iter()
        .map(|(id, value)| {
            let mut position = value.clone();
            position.book_id.clone_from(id);
            Ok((
                id.clone(),
                serde_json::to_value(PositionRecord::from_position(position))?,
            ))
        })
        .collect::<Result<IndexMap<_, _>>>()?;

    target.replace_all(metadata_values, position_values)?;
    Ok(LegacyImportReport {
        metadata: metadata.len(),
        positions: positions.len(),
        absent_book_ids: absent,
        already_imported: false,
    })
}

fn read_optional<T>(path: &Path) -> Result<T>
where
    T: serde::de::DeserializeOwned + Default,
{
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("decode legacy state at {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.into()),
    }
}
