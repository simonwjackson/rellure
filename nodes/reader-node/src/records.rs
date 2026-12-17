use crate::NodeId;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

/// Keys include the kind. Each member has an independent register so two
/// offline admissions cannot erase one another.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Membership(NodeId),
    /// Admission inbox; never confers access. Empty value closes a request.
    Request(NodeId),
    Progress(String),
}
/// Per-key counters, not timestamps. Absent counters are zero. A selective
/// write that skips the author's own last turn uses a fresh logical branch
/// counter. Use Record::author for attribution, not the set of vector keys.
pub type Version = BTreeMap<NodeId, u64>;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub key: Key,
    pub version: Version,
    pub author: NodeId,
    /// Opaque caller bytes for progress. Membership: UTF-8 name when admitted,
    /// empty on removal.
    pub value: Vec<u8>,
}
/// True for equal versions too. Never compare across keys.
pub(crate) fn covers(a: &Version, b: &Version) -> bool {
    b.iter()
        .all(|(id, n)| a.get(id).copied().unwrap_or_default() >= *n)
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Records(Vec<Record>);
impl Records {
    pub fn all(&self) -> &[Record] {
        &self.0
    }
    pub fn read(&self, key: &Key) -> Vec<Record> {
        self.0.iter().filter(|r| r.key == *key).cloned().collect()
    }
    pub fn prune_requests(&mut self, expired: impl Fn(&[u8]) -> bool) -> bool {
        let before = self.0.len();
        self.0.retain(|r| {
            !matches!(r.key, Key::Request(_)) || r.value.is_empty() || !expired(&r.value)
        });
        before != self.0.len()
    }
    pub fn membership(&self) -> Self {
        Self(
            self.0
                .iter()
                .filter(|r| matches!(r.key, Key::Membership(_) | Key::Request(_)))
                .cloned()
                .collect(),
        )
    }
    pub fn replace_group(&mut self, group: Self) -> io::Result<()> {
        self.0.retain(|r| matches!(r.key, Key::Progress(_)));
        for record in group.0 {
            if !matches!(record.key, Key::Membership(_) | Key::Request(_)) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.merge(record);
        }
        Ok(())
    }
    pub fn merge(&mut self, r: Record) -> bool {
        if self
            .0
            .iter()
            .any(|old| old.key == r.key && covers(&old.version, &r.version))
        {
            return false;
        }
        self.0
            .retain(|old| old.key != r.key || !covers(&r.version, &old.version));
        let i = self
            .0
            .partition_point(|old| (&old.key, &old.version) < (&r.key, &r.version));
        self.0.insert(i, r);
        true
    }
    pub fn write(&mut self, author: NodeId, key: Key, value: Vec<u8>) -> io::Result<Record> {
        self.write_from(author, key, value, None)
    }
    pub fn write_from(
        &mut self,
        author: NodeId,
        key: Key,
        value: Vec<u8>,
        parents: Option<&[Record]>,
    ) -> io::Result<Record> {
        let mut version = Version::new();
        let mut latest = 0;
        for r in self.0.iter().filter(|r| r.key == key) {
            latest = latest.max(r.version.get(&author).copied().unwrap_or_default());
            if parents.is_some_and(|p| !p.contains(r)) {
                continue;
            }
            for (&id, &n) in &r.version {
                let v = version.entry(id).or_default();
                *v = (*v).max(n)
            }
        }
        // Reusing or advancing the skipped counter would silently consume the
        // unchosen place. Allocate a distinct clock lane, not a new identity.
        let lane = if version.get(&author).copied().unwrap_or_default() < latest {
            iroh::SecretKey::generate().public()
        } else {
            author
        };
        let counter = version.entry(lane).or_default();
        *counter = counter.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
        let record = Record {
            key,
            version,
            author,
            value,
        };
        self.merge(record.clone());
        Ok(record)
    }
}
