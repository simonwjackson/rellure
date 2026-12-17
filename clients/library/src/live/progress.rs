use super::*;
use reader_node::{Key, Record};

use super::places::decode;
use super::records::Entry;
impl Device {
    /// Every progress read and write goes through here. A quarantined ID's
    /// heads may belong to two books, so none is shown or extended. Only
    /// heads bound to the entry's content are returned (see binding.rs); the
    /// rest stay in the store, untouched and never parents. Bound to
    /// `viewed` when given: the entry as the call first saw it, not as a
    /// refresh during an await left it.
    async fn heads_as(&self, id: &str, viewed: Option<&Entry>) -> Result<Vec<Record>> {
        self.joined().await?;
        self.records.borrow().entry(id)?;
        self.check(id).await?;
        let all = self.node.read(&Key::Progress(id.into())).await;
        let basis = match viewed {
            Some(entry) => self.basis_for(entry),
            None => self.basis(id)?,
        };
        let mut heads: Vec<Record> = all.into_iter().filter(|h| basis.shows(h)).collect();
        heads.sort_by_key(|r| r.author != self.node.id());
        Ok(heads)
    }
    /// The entry as listed now, before any await: the content a save or a
    /// resolve is for. None when the ID is not listed; `heads_as` reports it.
    fn view(&self, id: &str) -> Option<Entry> {
        self.records.borrow().entry(id).ok().cloned()
    }
    /// Refuse when the entry no longer lists the viewed content, or never
    /// listed the content the caller read the place in: a place read in one
    /// version must never be written for, or parented on, its replacement.
    /// NotFound, so a retry of the same call is not made again.
    fn still_viewed(&self, id: &str, content: &str, viewed: &Option<Entry>) -> Result<Entry> {
        let current = self.records.borrow().entry(id)?.clone();
        match viewed {
            Some(viewed) if viewed.content_key() == content && viewed.same_content(&current) => {
                Ok(current)
            }
            _ => Err(Failure::NotFound),
        }
    }
    /// Write and remember an unbound result under the entry it was for.
    /// Checked against `viewed` right before the write.
    async fn commit(
        &self,
        viewed: &Entry,
        value: Vec<u8>,
        parents: &[Record],
    ) -> Result<Option<Record>> {
        let id = viewed.id();
        self.still_viewed(id, &viewed.content_key(), &Some(viewed.clone()))?;
        let written = self.write_unmarked(id, value, parents, false).await?;
        if let Some(record) = &written {
            self.own(id, viewed.version(), record)?;
        }
        Ok(written)
    }
    async fn display(&self, heads: &[Record]) -> Result<Progress> {
        // Only bound or owned heads. An M1 row is never shown (migrate.rs).
        let Some(first) = heads.first() else {
            return Ok(Progress::Unread);
        };
        let local = decode(first)?;
        let Some(second) = heads.get(1) else {
            return Ok(Progress::Synced(local));
        };
        let members = self.node.members().await;
        let name = |r: &Record| {
            members
                .iter()
                .find(|m| m.id == r.author)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| r.author.to_string())
        };
        Ok(Progress::Conflict(Conflict {
            local,
            server: decode(second)?,
            local_name: name(first),
            server_name: name(second),
            version: blake3::hash(&serde_json::to_vec(&heads[..2]).map_err(unavailable)?)
                .to_string(),
        }))
    }
    /// The place of `id` as listed with `content`, the opened or tapped
    /// item's `Item::content`. NotFound when the device does not list that
    /// content: before any record is read, and again after each wait.
    pub(super) async fn progress(&self, id: &str, content: &str) -> Result<Progress> {
        let viewed = self.view(id);
        // Not joined, not listed and quarantined say so first.
        self.joined().await?;
        self.records.borrow().entry(id)?;
        self.check(id).await?;
        self.still_viewed(id, content, &viewed)?;
        let heads = self.heads_as(id, viewed.as_ref()).await?;
        self.still_viewed(id, content, &viewed)?;
        let progress = self.display(&heads).await?;
        self.still_viewed(id, content, &viewed)?;
        Ok(progress)
    }
    pub(super) async fn save(&self, id: &str, content: &str, place: Place) -> Result<Progress> {
        let viewed = self.view(id);
        let heads = self.heads_as(id, viewed.as_ref()).await?;
        // Before choosing parents: the heads were read for the viewed entry.
        let viewed = self.still_viewed(id, content, &viewed)?;
        let generation = viewed.generation_for(&place)?;
        let value = self.encode_bound(id, place, generation, viewed.content_version())?;
        // Continue a single shared place. During conflict heads() puts our
        // turn first if we have one; otherwise start an independent branch.
        let parents = match heads.as_slice() {
            [only] => std::slice::from_ref(only),
            [own, ..] if own.author == self.node.id() => std::slice::from_ref(own),
            _ => &[],
        };
        // A marker that lands after heads() refuses either write.
        if self
            .commit(&viewed, value.clone(), parents)
            .await?
            .is_none()
        {
            // Sync replaced our selected base during the save. Neither turn
            // saw the other, so retain both rather than overwriting the winner.
            // The retry is for the same viewed content, checked again.
            self.commit(&viewed, value, &[])
                .await?
                .ok_or(Failure::Unavailable)?;
        }
        self.progress(id, content).await
    }
    pub(super) async fn resolve(
        &self,
        id: &str,
        content: &str,
        shown: Conflict,
        choice: Choice,
    ) -> Result<Progress> {
        let viewed = self.view(id);
        let heads = self.heads_as(id, viewed.as_ref()).await?;
        // A pair shown in other content is refused, whatever it shows now.
        self.still_viewed(id, content, &viewed)?;
        if self.display(&heads).await? == Progress::Conflict(shown.clone()) {
            // After the display await, before choosing what to supersede.
            let viewed = self.still_viewed(id, content, &viewed)?;
            let place = match choice {
                Choice::Local => shown.local,
                Choice::Server => shown.server,
            };
            let generation = viewed.generation_for(&place)?;
            let value = self.encode_bound(id, place, generation, viewed.content_version())?;
            // Supersede only the shown pair; held heads and M1 rows survive.
            self.commit(&viewed, value, &heads[..2]).await?;
        }
        self.progress(id, content).await
    }
}
