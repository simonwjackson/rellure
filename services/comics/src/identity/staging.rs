//! One identity check against one library member.
//!
//! The mirror pass feeds each validated index page to [`Staging::add`],
//! which keeps only entries that share an ID with a local title. Memory is
//! therefore bounded by the local catalog, not by the peer's. An entry that
//! claims this title's own origin is kept too: the claim is only evidence
//! once its proof validates and its digest matches the local version. An index entry is only a claim: the pass supplies the
//! digest of every overlap whose origin proof it validated, the origin being
//! a current member, through [`Staging::verified`]. An overlap without one
//! never makes a conflict, whatever its size; the title stays unresolved.
//! The registry commits the result only after the whole index arrived.
use super::state::Side;
use super::titles::Title;
use crate::mirror::Entry;
use std::collections::BTreeMap;

pub struct Staging {
    pub(super) peer: String,
    pub(super) titles: BTreeMap<String, Title>,
    pub(super) overlaps: BTreeMap<String, Vec<Overlap>>,
    /// Local digests already attempted for this check, by ID. None records
    /// an attempt that found the file changed or unavailable; the commit
    /// does not try that ID again, and the title stays unresolved.
    pub(super) local_digests: BTreeMap<String, Option<String>>,
}

pub(super) struct Overlap {
    pub entry: Entry,
    /// The digest from a validated origin proof of exactly `entry`.
    pub verified: Option<String>,
    /// That proof, kept so a conflict can be shown to other members.
    pub proof: Option<crate::mirror::proof::Proof>,
}

/// What a finished check found for one local title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Finding {
    /// No conflict. `evidence` is true only when the member offered this
    /// ID and every offer has a validated proof whose digest equals the
    /// local version's: then the member's heads may apply to this title.
    /// An absent entry is no conflict, and no evidence.
    Agreed {
        evidence: bool,
    },
    /// An overlap without a validated origin proof, a same-size overlap
    /// without a local digest, or a title that cannot be opened safely.
    /// The title stays held.
    Unresolved,
    Conflict(Vec<Side>),
}

impl Staging {
    pub(super) fn new(peer: String, titles: Vec<Title>) -> Self {
        Self {
            peer,
            titles: titles.into_iter().map(|t| (t.id.clone(), t)).collect(),
            overlaps: BTreeMap::new(),
            local_digests: BTreeMap::new(),
        }
    }

    /// Feed one page of validated entries.
    pub fn add(&mut self, entries: &[Entry]) {
        for entry in entries {
            if !self.titles.contains_key(&entry.id) {
                continue;
            }
            let overlaps = self.overlaps.entry(entry.id.clone()).or_default();
            if !overlaps.iter().any(|o| o.entry.origin == entry.origin) {
                overlaps.push(Overlap {
                    entry: entry.clone(),
                    verified: None,
                    proof: None,
                });
            }
        }
    }

    /// Every overlap that has no validated origin proof yet. Another size
    /// needs one too: an unproven size is a claim any relay can make.
    pub fn wants_digest(&self) -> Vec<Entry> {
        self.overlaps
            .values()
            .flatten()
            .filter(|o| o.verified.is_none())
            .map(|o| o.entry.clone())
            .collect()
    }

    /// Record the digest of a validated origin proof for exactly `entry`,
    /// whose origin is a current member.
    pub fn verified(&mut self, entry: &Entry, digest: String) {
        self.record(entry, digest, None);
    }

    /// As [`Staging::verified`], keeping the validated proof itself.
    pub fn proved(&mut self, entry: &Entry, proof: crate::mirror::proof::Proof) {
        self.record(entry, proof.digest.clone(), Some(proof));
    }

    fn record(
        &mut self,
        entry: &Entry,
        digest: String,
        proof: Option<crate::mirror::proof::Proof>,
    ) {
        if let Some(o) = self
            .overlaps
            .get_mut(&entry.id)
            .and_then(|os| os.iter_mut().find(|o| o.entry.origin == entry.origin))
        {
            o.verified = Some(digest);
            o.proof = proof;
        }
    }

    /// Judge one title. `local` is its digest when the sizes call for one.
    pub(super) fn finding(&self, id: &str, local: Option<&str>) -> Finding {
        let title = &self.titles[id];
        if title.version.is_none() {
            return Finding::Unresolved;
        }
        let Some(overlaps) = self.overlaps.get(id) else {
            return Finding::Agreed { evidence: false };
        };
        let mut differing = Vec::new();
        let mut unresolved = false;
        let mut evidence = true;
        for o in overlaps {
            let shared_origin = o.entry.origin == title.origin;
            let same = match (o.verified.as_deref(), local) {
                // Unproven: no origin, size or digest from the index counts.
                (None, _) => None,
                (Some(_), _) if o.entry.bytes != title.bytes && !shared_origin => Some(false),
                (Some(remote), Some(local)) => Some(remote == local),
                (Some(_), None) => None,
            };
            match same {
                Some(true) => {}
                // Another version of this title's own origin: no conflict,
                // but its places describe other bytes.
                Some(false) if shared_origin => evidence = false,
                Some(false) => differing.push(Side {
                    origin: o.entry.origin.clone(),
                    name: o.entry.name.clone(),
                    bytes: o.entry.bytes,
                    digest: o.verified.clone(),
                    claim: o
                        .proof
                        .as_ref()
                        .map(|p| crate::mirror::proof::claim(&o.entry, p)),
                }),
                None => unresolved = true,
            }
        }
        if !differing.is_empty() {
            Finding::Conflict(differing)
        } else if unresolved {
            Finding::Unresolved
        } else {
            Finding::Agreed { evidence }
        }
    }

    /// Local titles whose digest the finding needs: those with a proven
    /// overlap of the same size or the same origin. An unproven overlap
    /// never needs one. Includes IDs already attempted; see
    /// [`Self::attempted`].
    pub fn needs_local_digest(&self) -> Vec<String> {
        self.overlaps
            .iter()
            .filter(|(id, os)| {
                let title = &self.titles[*id];
                os.iter().any(|o| {
                    o.verified.is_some()
                        && (o.entry.bytes == title.bytes || o.entry.origin == title.origin)
                })
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The local digest already attempted for `id`: Some(None) when the
    /// attempt found the file changed or unavailable.
    pub fn attempted(&self, id: &str) -> Option<Option<&str>> {
        self.local_digests.get(id).map(Option::as_deref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mirror::Kind;

    fn title(bytes: u64) -> Title {
        Title {
            id: "0123456789abcdef".into(),
            origin: "me".into(),
            name: "Issue.cbz".into(),
            bytes,
            version: Some("g".into()),
            digest: None,
            source: None,
        }
    }

    fn entry(origin: &str, bytes: u64) -> Entry {
        Entry {
            origin: origin.into(),
            id: "0123456789abcdef".into(),
            kind: Kind::Cbz,
            name: "Issue.cbz".into(),
            bytes,
            modified_secs: 0,
            modified_nanos: 0,
            generation: "v3-1-1".into(),
            digest: Some("f".repeat(64)),
        }
    }

    const ID: &str = "0123456789abcdef";

    #[test]
    fn a_different_size_is_a_conflict_only_with_a_proven_digest() {
        let mut s = Staging::new("p".into(), vec![title(10)]);
        let e = entry("other", 11);
        s.add(std::slice::from_ref(&e));
        assert_eq!(s.wants_digest(), vec![e.clone()]);
        assert_eq!(s.finding(ID, None), Finding::Unresolved);
        s.verified(&e, "a".repeat(64));
        assert!(s.wants_digest().is_empty());
        assert!(s.needs_local_digest().is_empty(), "the size decides");
        assert!(matches!(s.finding(ID, None), Finding::Conflict(_)));
    }

    #[test]
    fn one_unproven_overlap_beside_a_proven_agreement_stays_unresolved() {
        let mut s = Staging::new("p".into(), vec![title(10)]);
        let same = entry("same", 10);
        s.add(&[same.clone(), entry("claim", 12)]);
        s.verified(&same, "a".repeat(64));
        assert_eq!(s.finding(ID, Some(&"a".repeat(64))), Finding::Unresolved);
    }

    #[test]
    fn the_same_size_needs_verified_digests_and_ignores_the_index_digest() {
        let mut s = Staging::new("p".into(), vec![title(10)]);
        let e = entry("other", 10);
        s.add(std::slice::from_ref(&e));
        assert_eq!(s.wants_digest().len(), 1);
        assert_eq!(s.finding(ID, Some(&"f".repeat(64))), Finding::Unresolved);
        s.verified(&e, "a".repeat(64));
        assert!(matches!(
            s.finding(ID, Some(&"b".repeat(64))),
            Finding::Conflict(_)
        ));
        assert_eq!(
            s.finding(ID, Some(&"a".repeat(64))),
            Finding::Agreed { evidence: true }
        );
    }

    #[test]
    fn an_absent_entry_is_no_conflict_and_no_evidence() {
        let mut s = Staging::new("p".into(), vec![title(10)]);
        let mut other = entry("other", 99);
        other.id = "fedcba9876543210".into();
        s.add(&[other]);
        assert_eq!(s.finding(ID, None), Finding::Agreed { evidence: false });
    }

    #[test]
    fn a_shared_origin_claim_counts_only_with_a_proof_of_the_local_bytes() {
        let mut s = Staging::new("p".into(), vec![title(10)]);
        let claim = entry("me", 10);
        s.add(std::slice::from_ref(&claim));
        assert_eq!(s.finding(ID, Some(&"a".repeat(64))), Finding::Unresolved);
        s.verified(&claim, "a".repeat(64));
        assert_eq!(s.needs_local_digest(), vec![ID.to_owned()]);
        assert_eq!(
            s.finding(ID, Some(&"a".repeat(64))),
            Finding::Agreed { evidence: true }
        );
        // Another version of the same origin: no conflict, no evidence.
        assert_eq!(
            s.finding(ID, Some(&"b".repeat(64))),
            Finding::Agreed { evidence: false }
        );
    }
}
