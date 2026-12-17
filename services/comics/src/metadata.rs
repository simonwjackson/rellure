use crate::db::reader_state::{MetadataRecord, ReaderStateDatabase};
use crate::model::Book;
use anyhow::{anyhow, Result};
use proseql_native::NativeRuntime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    pub series: String,
    pub issue: Option<String>,
    pub year: Option<u32>,
}

#[derive(Debug)]
pub struct MetadataWrite {
    pub series: String,
    pub issue: Option<String>,
    pub year: Option<u32>,
}

impl BookMetadata {
    pub fn apply_to(&self, book: &mut Book) {
        book.series.clone_from(&self.series);
        book.issue.clone_from(&self.issue);
        book.year = self.year;
    }
}

#[derive(Debug)]
pub enum MetadataError {
    Invalid(String),
    Storage(anyhow::Error),
}

impl std::fmt::Display for MetadataError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Storage(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for MetadataError {}

pub struct MetadataStore {
    runtime: NativeRuntime,
}

impl MetadataStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let database = ReaderStateDatabase::open(path)?;
        Ok(Self::from_database(&database))
    }

    pub fn from_database(database: &ReaderStateDatabase) -> Self {
        Self {
            runtime: database.runtime(),
        }
    }

    pub fn get(&self, book_id: &str) -> Result<Option<BookMetadata>> {
        self.runtime
            .find_by_id("metadata", book_id)
            .map_err(|error| anyhow!(error.to_string()))?
            .map(|value| {
                serde_json::from_value::<MetadataRecord>(value)
                    .map(MetadataRecord::into_metadata)
                    .map_err(anyhow::Error::from)
            })
            .transpose()
    }

    pub fn apply(&self, book: &mut Book) {
        if let Ok(Some(metadata)) = self.get(&book.id) {
            metadata.apply_to(book);
        }
    }

    pub fn put(
        &self,
        book_id: &str,
        write: MetadataWrite,
    ) -> std::result::Result<BookMetadata, MetadataError> {
        let series = write.series.trim().to_string();
        if series.is_empty() {
            return Err(MetadataError::Invalid("series is required".into()));
        }
        if write
            .year
            .is_some_and(|year| !(1800..=2200).contains(&year))
        {
            return Err(MetadataError::Invalid(
                "year must be between 1800 and 2200".into(),
            ));
        }

        let metadata = BookMetadata {
            series,
            issue: write.issue.and_then(|issue| {
                let issue = issue.trim().to_string();
                (!issue.is_empty()).then_some(issue)
            }),
            year: write.year,
        };
        let record = MetadataRecord::from_metadata(book_id, metadata.clone());
        let value = serde_json::to_value(record)
            .map_err(anyhow::Error::from)
            .map_err(MetadataError::Storage)?;
        self.runtime
            .mutate(|database| {
                if database.find_by_id("metadata", book_id)?.is_some() {
                    let mut updates = value.as_object().cloned().unwrap_or_default();
                    updates.remove("id");
                    database.update("metadata", book_id, Value::Object(updates))?;
                } else {
                    database.create("metadata", value)?;
                }
                Ok(())
            })
            .map_err(|error| MetadataError::Storage(anyhow!(error.to_string())))?;
        Ok(metadata)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Book, Format};

    fn temp_directory() -> PathBuf {
        std::env::temp_dir().join(format!(
            "comic-metadata-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn book() -> Book {
        Book {
            id: "sonic-88".into(),
            series: "Filename title".into(),
            issue: Some("088".into()),
            year: Some(2026),
            format: Format::Cbr,
            source: PathBuf::from("issue.cbr"),
            source_name: "issue.cbr".into(),
            pages: 31,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        }
    }

    #[test]
    fn saved_metadata_survives_reload_and_overrides_scanned_values() {
        let directory = temp_directory();
        let path = directory.join("reader-state.json");
        let store = MetadataStore::load(path.clone()).unwrap();
        store
            .put(
                "sonic-88",
                MetadataWrite {
                    series: "Moth and Lantern".into(),
                    issue: Some("88".into()),
                    year: Some(2026),
                },
            )
            .unwrap();
        drop(store);

        let reloaded = MetadataStore::load(path).unwrap();
        let mut candidate = book();
        reloaded.apply(&mut candidate);

        assert_eq!(candidate.series, "Moth and Lantern");
        assert_eq!(candidate.issue.as_deref(), Some("88"));
        assert_eq!(candidate.year, Some(2026));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn applying_after_concurrent_writes_uses_the_store_winner() {
        let directory = temp_directory();
        let store = MetadataStore::load(directory.join("reader-state.json")).unwrap();
        store
            .put(
                "sonic-88",
                MetadataWrite {
                    series: "Older request".into(),
                    issue: None,
                    year: None,
                },
            )
            .unwrap();
        store
            .put(
                "sonic-88",
                MetadataWrite {
                    series: "Newer request".into(),
                    issue: None,
                    year: None,
                },
            )
            .unwrap();

        let mut candidate = book();
        store.apply(&mut candidate);
        assert_eq!(candidate.series, "Newer request");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn metadata_is_trimmed_and_blank_optional_values_are_cleared() {
        let directory = temp_directory();
        let store = MetadataStore::load(directory.join("reader-state.json")).unwrap();
        let saved = store
            .put(
                "sonic-88",
                MetadataWrite {
                    series: "  Moth  ".into(),
                    issue: Some("  ".into()),
                    year: None,
                },
            )
            .unwrap();

        assert_eq!(saved.series, "Moth");
        assert_eq!(saved.issue, None);
        assert_eq!(saved.year, None);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn failed_persistence_does_not_change_visible_metadata() {
        let directory = temp_directory();
        let path = directory.join("reader-state.json");
        let store = MetadataStore::load(path).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        std::fs::write(&directory, b"block parent directory").unwrap();

        assert!(matches!(
            store.put(
                "sonic-88",
                MetadataWrite {
                    series: "Unsaved title".into(),
                    issue: None,
                    year: None,
                },
            ),
            Err(MetadataError::Storage(_))
        ));
        let mut candidate = book();
        store.apply(&mut candidate);
        assert_eq!(candidate.series, "Filename title");
        let _ = std::fs::remove_file(directory);
    }

    #[test]
    fn blank_series_and_implausible_years_are_rejected() {
        let directory = temp_directory();
        let store = MetadataStore::load(directory.join("reader-state.json")).unwrap();

        assert!(store
            .put(
                "sonic-88",
                MetadataWrite {
                    series: " ".into(),
                    issue: None,
                    year: None
                },
            )
            .is_err());
        assert!(store
            .put(
                "sonic-88",
                MetadataWrite {
                    series: "Moth".into(),
                    issue: None,
                    year: Some(1200)
                },
            )
            .is_err());
        let _ = std::fs::remove_dir_all(directory);
    }
}
