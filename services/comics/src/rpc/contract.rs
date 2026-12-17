use crate::epub::publication::{
    PublicationManifest, PublicationResource, PublicationResourceKind, PublicationTocEntry,
};
use crate::metadata::BookMetadata;
use crate::model::{
    Book, BookPosition, BookPositionLocator, Format, Page, Position, ProseFailure, ProsePublication,
};
pub use comics_rpc::*;

impl From<Format> for RpcFormat {
    fn from(value: Format) -> Self {
        match value {
            Format::Cbz => Self::Cbz,
            Format::Cbr => Self::Cbr,
            Format::Pdf => Self::Pdf,
        }
    }
}

impl From<Book> for RpcBook {
    fn from(value: Book) -> Self {
        Self {
            id: value.id,
            series: value.series,
            issue: value.issue,
            year: value.year,
            format: value.format.into(),
            source_name: value.source_name,
            pages: value.pages,
            cover: value.cover,
            cover_aspect: value.cover_aspect,
            ingest_error: value.ingest_error,
        }
    }
}

impl From<Page> for RpcPage {
    fn from(value: Page) -> Self {
        Self {
            page: value.page,
            source_page: value.source_page,
            src: value.src,
            width: value.width,
            height: value.height,
            aspect: value.aspect,
            #[cfg(feature = "panels")]
            panels: value.panels,
            #[cfg(not(feature = "panels"))]
            panels: RpcPanels::NotAnalysed,
        }
    }
}

impl From<Position> for RpcPosition {
    fn from(value: Position) -> Self {
        Self {
            book_id: value.book_id,
            page: value.page,
            revision: value.revision.into(),
            pipeline_version: value.pipeline_version,
            device_id: value.device_id,
            updated_at: value.updated_at,
        }
    }
}

impl From<BookMetadata> for RpcMetadata {
    fn from(value: BookMetadata) -> Self {
        Self {
            series: value.series,
            issue: value.issue,
            year: value.year,
        }
    }
}

impl From<ProsePublication> for RpcBookPublication {
    fn from(value: ProsePublication) -> Self {
        Self {
            id: value.id,
            title: value.title,
            authors: value.authors,
            language: value.language,
            year: value.year,
            source_name: value.source_name,
            source_signature: value.source_signature,
            generation: value.generation,
            version: Some(value.version),
            cover: value.cover,
        }
    }
}

impl From<ProseFailure> for RpcBookFailure {
    fn from(value: ProseFailure) -> Self {
        Self {
            id: value.id,
            title: value.title,
            source_name: value.source_name,
            category: value.category,
            reason: value.reason,
            detail: value.detail,
            resource: value.resource,
        }
    }
}

/// A publication manifest on the wire: `generation` is the publication's
/// place authority, `version` the manifest's derivative version.
pub fn publication_manifest(
    manifest: PublicationManifest,
    generation: &str,
) -> Result<RpcPublicationManifest, std::num::TryFromIntError> {
    let mut manifest = RpcPublicationManifest::try_from(manifest)?;
    manifest.generation = generation.to_owned();
    Ok(manifest)
}

impl TryFrom<PublicationManifest> for RpcPublicationManifest {
    type Error = std::num::TryFromIntError;

    fn try_from(value: PublicationManifest) -> Result<Self, Self::Error> {
        Ok(Self {
            book_id: value.book_id,
            version: Some(value.generation.clone()),
            generation: value.generation,
            title: value.title,
            authors: value.authors,
            language: value.language,
            year: value.year,
            cover_href: value.cover,
            reading_order: value.reading_order,
            table_of_contents: value
                .table_of_contents
                .into_iter()
                .map(Into::into)
                .collect(),
            resources: value
                .resources
                .into_iter()
                .map(TryInto::try_into)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

impl TryFrom<PublicationResource> for RpcPublicationResource {
    type Error = std::num::TryFromIntError;

    fn try_from(value: PublicationResource) -> Result<Self, Self::Error> {
        let (kind, text_weight, width, height) = match value.kind {
            PublicationResourceKind::ProseDocument { text_weight } => (
                RpcPublicationResourceKind::ProseDocument,
                Some(RpcTextWeight(text_weight.try_into()?)),
                None,
                None,
            ),
            PublicationResourceKind::RasterImage { width, height } => (
                RpcPublicationResourceKind::RasterImage,
                None,
                Some(width),
                Some(height),
            ),
            PublicationResourceKind::Stylesheet => {
                (RpcPublicationResourceKind::Stylesheet, None, None, None)
            }
        };
        Ok(Self {
            href: value.href,
            url: value.url,
            media_type: value.media_type,
            bytes: RpcByteLength(value.bytes.try_into()?),
            digest: value.digest,
            kind,
            text_weight,
            width,
            height,
        })
    }
}

impl From<PublicationTocEntry> for RpcPublicationTocEntry {
    fn from(value: PublicationTocEntry) -> Self {
        Self {
            label: value.label,
            url: value.url,
            children: value.children.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<BookPositionLocator> for RpcBookPositionLocator {
    fn from(value: BookPositionLocator) -> Self {
        Self {
            generation: value.generation,
            resource: value.resource,
            selector: value.selector,
            character_offset: value.character_offset,
            text_context: value.text_context,
            resource_progression: value.resource_progression,
            chapter_label: value.chapter_label,
            chapter_href: value.chapter_href,
            whole_book_progression: value.whole_book_progression,
        }
    }
}

impl From<BookPosition> for RpcBookPosition {
    fn from(value: BookPosition) -> Self {
        Self {
            book_id: value.book_id,
            locator: value.locator.into(),
            revision: value.revision.into(),
            device_id: value.device_id,
            updated_at: value.updated_at,
        }
    }
}
