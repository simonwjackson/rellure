use proseql_engine::descriptor::{
    CollectionDescriptor, IdStrategy, SchemaNode, StructField, ValidationMode,
};

fn field(name: &str, schema: SchemaNode) -> StructField {
    StructField {
        name: name.to_string(),
        schema,
    }
}

fn optional(schema: SchemaNode) -> SchemaNode {
    SchemaNode::Optional(Box::new(schema))
}

fn descriptor(name: &str, mut fields: Vec<StructField>) -> CollectionDescriptor {
    if !fields.iter().any(|field| field.name == "createdAt") {
        fields.push(field("createdAt", optional(SchemaNode::Str)));
    }
    if !fields.iter().any(|field| field.name == "updatedAt") {
        fields.push(field("updatedAt", optional(SchemaNode::Str)));
    }
    CollectionDescriptor {
        name: name.to_string(),
        schema: SchemaNode::Struct { fields },
        id_strategy: IdStrategy::Provided,
        relationships: vec![],
        indexes: vec![],
        unique_fields: vec![],
        before_create_hooks: vec![],
        after_create_hooks: vec![],
        before_update_hooks: vec![],
        after_update_hooks: vec![],
        before_delete_hooks: vec![],
        after_delete_hooks: vec![],
        on_change_hooks: vec![],
        computed_fields: vec![],
        search_index: vec![],
        id_generator: None,
        version: Some(1),
        migrations: vec![],
        append_only: false,
        validation_mode: ValidationMode::Strict,
    }
}

/// A collection added after the shipped server (c303a6f), at version 0.
/// Stores written by that server do not contain it, and ProseQL reads an
/// absent collection as version 0: at version 1 with no migrations it
/// refuses to open them. At version 0 the collection starts empty and no
/// migration is needed. Raising its version later needs a migration from 0.
fn added(mut descriptor: CollectionDescriptor) -> CollectionDescriptor {
    descriptor.version = Some(0);
    descriptor
}

pub fn books() -> CollectionDescriptor {
    descriptor(
        "books",
        vec![
            field("id", SchemaNode::Str),
            field("series", SchemaNode::Str),
            field("issue", optional(SchemaNode::Str)),
            field("year", optional(SchemaNode::Num)),
            field("format", SchemaNode::Str),
            field("source", SchemaNode::Str),
            field("sourceName", SchemaNode::Str),
            field("pages", SchemaNode::Num),
            field("cover", optional(SchemaNode::Str)),
            field("coverAspect", optional(SchemaNode::Num)),
            field("ingestError", optional(SchemaNode::Str)),
            field("sourceSignature", SchemaNode::Str),
        ],
    )
}

fn string_array() -> SchemaNode {
    SchemaNode::Array {
        item: Box::new(SchemaNode::Str),
    }
}

fn page_schema() -> SchemaNode {
    SchemaNode::Struct {
        fields: vec![
            field("page", SchemaNode::Num),
            field("sourcePage", SchemaNode::Num),
            field("src", SchemaNode::Str),
            field("width", SchemaNode::Num),
            field("height", SchemaNode::Num),
            field("aspect", SchemaNode::Num),
            field(
                "panels",
                optional(SchemaNode::Struct {
                    fields: vec![
                        field("status", SchemaNode::Str),
                        field(
                            "boxes",
                            optional(SchemaNode::Array {
                                item: Box::new(SchemaNode::Struct {
                                    fields: ["x", "y", "w", "h"]
                                        .map(|name| field(name, SchemaNode::Num))
                                        .into(),
                                }),
                            }),
                        ),
                    ],
                }),
            ),
        ],
    }
}

pub fn manifests() -> CollectionDescriptor {
    descriptor(
        "manifests",
        vec![
            field("id", SchemaNode::Str),
            field("bookId", SchemaNode::Str),
            field("pipelineVersion", SchemaNode::Num),
            field("sourceSignature", SchemaNode::Str),
            field("generation", SchemaNode::Str),
            field(
                "pages",
                SchemaNode::Array {
                    item: Box::new(page_schema()),
                },
            ),
            field("sourceStamp", optional(SchemaNode::Str)),
        ],
    )
}

pub fn prose_publications() -> CollectionDescriptor {
    descriptor(
        "prosePublications",
        vec![
            field("id", SchemaNode::Str),
            field("rootIdentity", optional(SchemaNode::Str)),
            field("title", SchemaNode::Str),
            field("authors", string_array()),
            field("language", SchemaNode::Str),
            field("year", optional(SchemaNode::Num)),
            field("source", SchemaNode::Str),
            field("sourceName", SchemaNode::Str),
            field("sourceSignature", SchemaNode::Str),
            field("generation", SchemaNode::Str),
            field("version", optional(SchemaNode::Str)),
            field("sourceStamp", optional(SchemaNode::Str)),
            field("cover", optional(SchemaNode::Str)),
        ],
    )
}

pub fn prose_failures() -> CollectionDescriptor {
    descriptor(
        "proseFailures",
        vec![
            field("id", SchemaNode::Str),
            field("rootIdentity", optional(SchemaNode::Str)),
            field("title", SchemaNode::Str),
            field("source", SchemaNode::Str),
            field("sourceName", SchemaNode::Str),
            field("category", SchemaNode::Str),
            field("reason", SchemaNode::Str),
            field("detail", SchemaNode::Str),
            field("resource", optional(SchemaNode::Str)),
        ],
    )
}

pub fn ingest_failures() -> CollectionDescriptor {
    descriptor(
        "ingestFailures",
        vec![
            field("id", SchemaNode::Str),
            field("bookId", SchemaNode::Str),
            field("message", SchemaNode::Str),
        ],
    )
}

pub fn metadata() -> CollectionDescriptor {
    descriptor(
        "metadata",
        vec![
            field("id", SchemaNode::Str),
            field("series", SchemaNode::Str),
            field("issue", optional(SchemaNode::Str)),
            field("year", optional(SchemaNode::Num)),
        ],
    )
}

/// Saves kept on this server while their title is held, one per item and
/// edition (`id` is `<bookId>@<edition>`; the edition is the content version
/// the save was made on, empty when unbound). `operation` names this hold
/// uniquely; its release writes the node receipt `held:<operation>`.
/// `place` is the saved position record as JSON, its `nodeHeads` the
/// authorized parent stamp or empty.
pub fn held_saves() -> CollectionDescriptor {
    added(descriptor(
        "heldSaves",
        vec![
            field("id", SchemaNode::Str),
            field("bookId", SchemaNode::Str),
            field("edition", SchemaNode::Str),
            field("operation", SchemaNode::Str),
            field("place", SchemaNode::Str),
        ],
    ))
}

/// Rows a verified save or projection replaced while they named no bytes,
/// kept as evidence (`id` is `<bookId>@<blake3 of the row>`; `place` is the
/// row as JSON).
pub fn legacy_places() -> CollectionDescriptor {
    added(descriptor(
        "legacyPlaces",
        vec![
            field("id", SchemaNode::Str),
            field("bookId", SchemaNode::Str),
            field("place", SchemaNode::Str),
        ],
    ))
}

/// One revision high-water per item (`id` is the book ID): the highest
/// revision any place of the item was committed at, held or projected.
pub fn revision_marks() -> CollectionDescriptor {
    added(descriptor(
        "revisionMarks",
        vec![
            field("id", SchemaNode::Str),
            field("revision", SchemaNode::Num),
        ],
    ))
}

pub fn positions() -> CollectionDescriptor {
    descriptor(
        "positions",
        vec![
            field("id", SchemaNode::Str),
            field("bookId", SchemaNode::Str),
            field("kind", optional(SchemaNode::Str)),
            field("nodeHeads", optional(SchemaNode::Str)),
            field("page", SchemaNode::Num),
            field("revision", SchemaNode::Num),
            field("pipelineVersion", SchemaNode::Num),
            field("publicationGeneration", optional(SchemaNode::Str)),
            field("resource", optional(SchemaNode::Str)),
            field("selector", optional(SchemaNode::Str)),
            field("characterOffset", optional(SchemaNode::Num)),
            field("textContext", optional(SchemaNode::Str)),
            field("resourceProgression", optional(SchemaNode::Num)),
            field("chapterLabel", optional(SchemaNode::Str)),
            field("chapterHref", optional(SchemaNode::Str)),
            field("wholeBookProgression", optional(SchemaNode::Num)),
            field("deviceId", SchemaNode::Str),
            field("updatedAt", SchemaNode::Str),
            field("contentVersion", optional(SchemaNode::Str)),
        ],
    )
}
