use super::*;
use reader_node::Record;
// Node records share the web bridge's RPC payload, not its revision order.
pub(super) fn decode(head: &Record) -> Result<Place> {
    if let Ok(p) = serde_json::from_slice::<RpcPosition>(&head.value) {
        return Ok(Place::Comic { page: p.page });
    }
    let p: RpcBookPosition = serde_json::from_slice(&head.value).map_err(unavailable)?;
    Ok(Place::Book {
        chapter: p.locator.resource,
        chapter_share: p.locator.resource_progression,
        book_share: p.locator.whole_book_progression,
    })
}
impl Device {
    /// A place record bound to `content_version`: the content the place was
    /// viewed in, which the entry may no longer list. Never the entry cached
    /// now on behalf of a place read earlier.
    pub(super) fn encode_bound(
        &self,
        id: &str,
        place: Place,
        generation: Option<String>,
        content_version: Option<String>,
    ) -> Result<Vec<u8>> {
        let book_id = id.to_string();
        let device_id = self.node.id().to_string();
        let updated_at = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(unavailable)?;
        let revision = RpcRevision(0);
        match place {
            Place::Comic { page } => serde_json::to_vec(&BoundRecord {
                content_version,
                place: RpcPosition {
                    book_id,
                    device_id,
                    page,
                    updated_at,
                    revision,
                    pipeline_version: self
                        .records
                        .borrow()
                        .pipelines
                        .get(id)
                        .copied()
                        .unwrap_or(0),
                },
            }),
            Place::Book {
                chapter,
                chapter_share,
                book_share,
            } => serde_json::to_vec(&BoundRecord {
                content_version,
                place: RpcBookPosition {
                    book_id,
                    device_id,
                    revision,
                    updated_at,
                    locator: RpcBookPositionLocator {
                        generation: generation.ok_or(Failure::NotFound)?,
                        resource: chapter.clone(),
                        selector: format!("[data-native-share=\"{chapter_share}\"]"),
                        character_offset: 0,
                        text_context: String::new(),
                        resource_progression: chapter_share,
                        chapter_label: None,
                        chapter_href: Some(chapter),
                        whole_book_progression: book_share,
                    },
                },
            }),
        }
        .map_err(unavailable)
    }
}
