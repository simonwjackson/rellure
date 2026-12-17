//! Which stored rows may show, as this server's saves and replays decided,
//! in the order of the snapshots they decided on.
//!
//! A decision names the exact stored row it is about ([`row_key`]), so it
//! never covers a later row under the same item: a save's new row is not
//! hidden by a mark on the row it replaced. Each decision carries the
//! sequence number of its snapshot, taken under the reader-state lock
//! together with the reads it decides on (a save inside its commit, a
//! replay inside one read of the row and its heads). Of two decisions about
//! one row the one from the later snapshot wins, whichever is applied last.
use crate::db::reader_state::PositionRecord;
use std::collections::HashMap;

/// How many rows per item keep their latest decision. Only the stored row
/// matters; a few more absorb decisions about rows just replaced.
const ROWS_KEPT: usize = 4;

/// The identity of a stored row: every field but `updatedAt`, which
/// ProseQL may rewrite. The revision, stamp, binding and the whole place
/// are in it, so a later row under the same item never shares it.
pub(crate) fn row_key(record: &PositionRecord) -> String {
    let mut row = record.clone();
    row.updated_at = String::new();
    let bytes = serde_json::to_vec(&row).unwrap_or_default();
    blake3::hash(&bytes).to_hex()[..32].to_owned()
}

/// What a decision does to the identity registry's persisted mark, which
/// keeps a hide across a restart.
pub(super) enum Mark {
    /// Leave it as it is.
    Keep,
    /// Hide this row; within the reserve when `within` is given.
    Hide {
        within: Option<crate::ingest::space::Room>,
    },
    /// Lift a mark on this row (or a row-less one).
    Lift {
        within: Option<crate::ingest::space::Room>,
    },
}

/// One decision about the stored row `row` of an item.
pub(super) struct Decision {
    pub seq: u64,
    pub row: String,
    pub shown: bool,
    pub mark: Mark,
}

struct Applied {
    seq: u64,
    row: String,
    shown: bool,
}

#[derive(Default)]
pub(super) struct Decisions {
    next: u64,
    items: HashMap<String, Vec<Applied>>,
    /// Per item, each row a commit is storing with a shown decision still
    /// to apply after it is durable, with that decision's snapshot. Keyed
    /// by row and snapshot, so one commit's entry never displaces
    /// another's. Recorded
    /// under the reader-state lock inside the commit; it counts only for
    /// that exact row, so only once the commit made the row durable (a
    /// rolled-back commit leaves no such row, and its entry is removed).
    /// Reads see the row from the moment the commit releases the lock.
    pending: HashMap<String, Vec<(u64, String)>>,
}

impl Decisions {
    /// The sequence number of a snapshot being read now.
    pub fn snapshot(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// The decision about exactly this row, if any: an applied decision
    /// from a later snapshot than a pending one wins over it.
    pub fn about(&self, id: &str, row: &str) -> Option<bool> {
        let applied = self
            .items
            .get(id)
            .and_then(|rows| rows.iter().find(|a| a.row == row));
        let pending = self.pending.get(id).and_then(|rows| {
            rows.iter()
                .filter(|(_, r)| r == row)
                .map(|(seq, _)| *seq)
                .max()
        });
        match (applied, pending) {
            (Some(applied), Some(seq)) if applied.seq > seq => Some(applied.shown),
            (_, Some(_)) => Some(true),
            (applied, None) => applied.map(|a| a.shown),
        }
    }

    /// Record that the commit running now stores `row` of `id`, decided
    /// on snapshot `seq`, to show once durable (see `pending`).
    pub fn pend(&mut self, id: &str, seq: u64, row: &str) {
        self.pending
            .entry(id.to_owned())
            .or_default()
            .push((seq, row.to_owned()));
    }

    /// The commit that stored `row` of `id` on snapshot `seq` returned:
    /// that entry goes (its decision applied, or the commit failed), and
    /// only that one.
    pub fn unpend(&mut self, id: &str, seq: u64, row: &str) {
        if let Some(rows) = self.pending.get_mut(id) {
            rows.retain(|(s, r)| !(*s == seq && r == row));
            if rows.is_empty() {
                self.pending.remove(id);
            }
        }
    }

    /// The row of the latest applied decision about `id`.
    pub fn latest_row(&self, id: &str) -> Option<String> {
        self.items
            .get(id)?
            .iter()
            .max_by_key(|a| a.seq)
            .map(|a| a.row.clone())
    }

    /// False when a decision from a later snapshot about this row applied.
    /// The same snapshot's decision applies again (a projection applies its
    /// shown decision under the lock, then persists its mark).
    pub fn applies(&self, id: &str, seq: u64, row: &str) -> bool {
        self.items
            .get(id)
            .and_then(|rows| rows.iter().find(|a| a.row == row))
            .is_none_or(|a| a.seq <= seq)
    }

    pub fn apply(&mut self, id: &str, seq: u64, row: &str, shown: bool) {
        let rows = self.items.entry(id.to_owned()).or_default();
        match rows.iter_mut().find(|a| a.row == row) {
            Some(applied) => {
                applied.seq = seq;
                applied.shown = shown;
            }
            None => {
                rows.push(Applied {
                    seq,
                    row: row.to_owned(),
                    shown,
                });
                if rows.len() > ROWS_KEPT {
                    rows.sort_by_key(|a| std::cmp::Reverse(a.seq));
                    rows.truncate(ROWS_KEPT);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_later_snapshot_wins_whichever_applies_last() {
        let mut decisions = Decisions::default();
        let save = decisions.snapshot();
        let replay = decisions.snapshot();
        assert!(decisions.applies("a", replay, "r"));
        decisions.apply("a", replay, "r", false);
        assert!(!decisions.applies("a", save, "r"), "the save read earlier");
        assert_eq!(decisions.about("a", "r"), Some(false));
        assert_eq!(decisions.about("a", "other"), None, "rows are separate");
        assert!(decisions.applies("a", save, "other"));
    }

    #[test]
    fn a_pending_row_shows_until_a_later_snapshot_decides_otherwise() {
        let mut decisions = Decisions::default();
        let save = decisions.snapshot();
        decisions.pend("a", save, "r");
        assert_eq!(decisions.about("a", "r"), Some(true), "pending shows");
        assert_eq!(decisions.about("a", "other"), None, "only that row");
        let replay = decisions.snapshot();
        decisions.apply("a", replay, "r", false);
        assert_eq!(decisions.about("a", "r"), Some(false), "a later hide wins");
        decisions.unpend("a", save, "r");
        assert_eq!(decisions.about("a", "r"), Some(false));
        let mut failed = Decisions::default();
        let seq = failed.snapshot();
        failed.pend("a", seq, "r");
        failed.unpend("a", seq, "r");
        assert_eq!(
            failed.about("a", "r"),
            None,
            "a failed commit shows nothing"
        );
    }

    /// Save A commits and waits for its decision; save B on the same item
    /// records its row, then fails and rolls back. A's durable row keeps
    /// showing: B's entry never displaces A's.
    #[test]
    fn a_failed_later_commit_never_hides_an_earlier_pending_row() {
        let mut decisions = Decisions::default();
        let a = decisions.snapshot();
        decisions.pend("item", a, "row-a");
        let b = decisions.snapshot();
        decisions.pend("item", b, "row-b");
        decisions.unpend("item", b, "row-b");
        assert_eq!(
            decisions.about("item", "row-a"),
            Some(true),
            "A still shows"
        );
        assert_eq!(decisions.about("item", "row-b"), None, "B never stored");
        let replay = decisions.snapshot();
        decisions.apply("item", replay, "row-a", false);
        assert_eq!(
            decisions.about("item", "row-a"),
            Some(false),
            "a later hide wins"
        );
    }
}
