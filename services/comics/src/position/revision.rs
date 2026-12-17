//! One durable revision high-water per item, shared by every place the
//! item takes: saves on the projected row, holds of any edition, and the
//! projection after a release. A new revision is always above the mark and
//! the stored row, and every committed revision raises the mark in the
//! same commit, so no revision of an item is ever issued twice, also after
//! a hold is deleted, a file is replaced or the server restarts. A delayed
//! save made on an earlier revision therefore never matches a newer place.
//!
//! An item with no mark yet (its holds and row predate marks) seeds it from
//! the row and every hold of the item, of any edition. A mutation cannot
//! list a collection, so the caller reads the item's hold keys before its
//! commit ([`Seed`]), and only while the mark is absent: once one revision
//! is allocated the mark exists and allocation is one lookup. A hold made
//! in between raises the mark itself, so a missing key never matters.
use proseql_engine::errors::EngineError;
use proseql_native::NativeMutation;

const MARKS: &str = "revisionMarks";
const HELD: &str = "heldSaves";

/// The hold keys an item's absent mark is seeded from, read before the
/// commit; empty when the item has a mark.
#[derive(Default)]
pub(super) struct Seed(Vec<String>);

impl super::Positions {
    /// The seed for allocating a revision of `id` in the next commit.
    pub(super) fn revision_seed(&self, id: &str) -> Seed {
        match self.runtime.find_by_id(MARKS, id) {
            Ok(Some(_)) => Seed::default(),
            _ => Seed(self.hold_keys(id)),
        }
    }
}

/// The highest revision any of `keys`' holds took.
fn held(db: &NativeMutation<'_>, keys: &[String]) -> Result<u64, EngineError> {
    let mut highest = 0;
    for key in keys {
        let Some(hold) = db.find_by_id(HELD, key)? else {
            continue;
        };
        let revision = hold
            .get("place")
            .and_then(|place| place.as_str())
            .and_then(|place| serde_json::from_str::<serde_json::Value>(place).ok())
            .and_then(|place| place.get("revision")?.as_u64())
            .ok_or_else(|| super::operation_error("decode", "a hold names no revision"))?;
        highest = highest.max(revision);
    }
    Ok(highest)
}

fn mark(db: &NativeMutation<'_>, id: &str) -> Result<Option<u64>, EngineError> {
    Ok(db
        .find_by_id(MARKS, id)?
        .and_then(|value| value.get("revision")?.as_u64()))
}

/// The next revision of `id`, above its mark and its stored row's
/// revision `row`; with no mark, above every hold `seed` names too.
pub(super) fn next(
    db: &NativeMutation<'_>,
    id: &str,
    row: Option<u64>,
    seed: &Seed,
) -> Result<u64, EngineError> {
    let floor = match mark(db, id)? {
        Some(mark) => mark,
        None => held(db, &seed.0)?,
    };
    floor.max(row.unwrap_or(0)).checked_add(1).ok_or_else(|| {
        super::operation_error("revision-overflow", "position revision cannot advance")
    })
}

/// Record that `revision` of `id` was committed, inside that commit.
pub(super) fn raise(
    db: &mut NativeMutation<'_>,
    id: &str,
    revision: u64,
) -> Result<(), EngineError> {
    match mark(db, id)? {
        Some(current) if current >= revision => Ok(()),
        Some(_) => db
            .update(MARKS, id, serde_json::json!({"revision": revision}))
            .map(|_| ()),
        None => db
            .create(MARKS, serde_json::json!({"id": id, "revision": revision}))
            .map(|_| ()),
    }
}
