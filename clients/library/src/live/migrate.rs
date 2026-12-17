//! M1 kept each place in `positions`, with no digest of the bytes it was
//! read in and no node identity for the server. Nothing proves which content
//! a row belongs to (D27): the original may have been replaced since, and the
//! entry cached now is no evidence. So rows stay on disk as they are, and are
//! never shown, published, resolved or superseded. Only their display order
//! is imported, once, before the first introduction.
use super::*;
impl Device {
    pub(super) fn migrate(&self) -> Result<()> {
        let mut recent: Vec<(i64, String)> = {
            let records = self.records.borrow();
            if !records.recent.is_empty() {
                return Ok(());
            }
            records
                .positions
                .iter()
                .filter(|(id, _)| !self.quarantined(id))
                .filter_map(|(id, row)| {
                    let updated = row.get("updated")?.as_i64()?;
                    (updated > 0).then(|| (updated, id.clone()))
                })
                .collect()
        };
        if recent.is_empty() {
            return Ok(());
        }
        recent.sort_by(|a, b| b.cmp(a));
        self.update(|r| {
            r.recent = recent.into_iter().map(|(_, id)| id).collect();
            Ok(())
        })
    }
}
