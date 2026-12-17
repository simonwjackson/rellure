//! Identity-conflict evidence: the value of an `identity/conflict/<id>`
//! marker record.
//!
//! A marker counts only when all of these hold:
//! - it parses as version 2, within [`MAX_EVIDENCE_BYTES`], with no unknown
//!   or malformed field;
//! - it holds two [`Claim`]s for the marker's ID, each a manifest signed by
//!   its own origin; the origins are distinct node IDs;
//! - the two digests decode to different bytes (hex case does not matter);
//! - both origins are allowed by the verifier (a current member: an offline
//!   member counts, a removed one does not);
//! - an allowed endorser signed this exact evidence under
//!   [`Purpose::ConflictEndorsement`]. A library endorses only after it
//!   checked both origins as libraries itself.
//!
//! Membership alone never authorises a marker: any member, a reader too,
//! can sign a manifest with its own key. The endorsement binds the claim to
//! a node the verifier knows as a library. The record's author is never
//! consulted; it is not authenticated for this purpose.
use crate::manifest::Manifest;
use crate::{hex, unhex};
use reader_node::{Node, NodeId, Purpose, SIGNATURE_BYTES};
use serde::{Deserialize, Serialize};

/// A larger marker is refused before it is parsed.
pub const MAX_EVIDENCE_BYTES: usize = 8 * 1024;
/// At most this many heads of one marker key are examined.
pub const MAX_HEADS: usize = 16;
const VERSION: u32 = 2;

/// One origin's signed statement about its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Claim {
    pub manifest: Manifest,
    pub digest: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub v: u32,
    pub id: String,
    pub claims: [Claim; 2],
    pub endorser: String,
    pub endorsement: String,
}

/// Why a marker value is not evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    Size,
    Malformed,
    Version,
    /// A claim names another ID than the marker.
    Item,
    /// A claim's origin signature does not hold.
    Signature,
    /// Both claims come from one origin.
    SameOrigin,
    /// Both claims describe the same bytes.
    SameBytes,
    /// An origin is not allowed, for example removed from the group.
    Origin,
    /// The endorser is not allowed, or its signature does not hold.
    Endorsement,
}

impl Claim {
    fn origin(&self) -> Result<NodeId, Rejected> {
        self.manifest
            .origin
            .parse()
            .map_err(|_| Rejected::Malformed)
    }

    fn well_formed(&self) -> bool {
        let m = &self.manifest;
        (1..=255).contains(&m.name.len())
            && (1..=96).contains(&m.generation.len())
            && (1..=8).contains(&m.kind.len())
            && m.kind.bytes().all(|b| b.is_ascii_alphanumeric())
            && m.modified_nanos < 1_000_000_000
            && unhex::<32>(&self.digest).is_some()
    }
}

/// The bytes an endorser signs: the marker ID and both claims in order.
fn endorsed(id: &str, claims: &[Claim; 2]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(1024);
    bytes.extend_from_slice(&(id.len() as u32).to_be_bytes());
    bytes.extend_from_slice(id.as_bytes());
    for claim in claims {
        let manifest = claim.manifest.encode(&claim.digest);
        bytes.extend_from_slice(&(manifest.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&manifest);
        bytes.extend_from_slice(&(claim.signature.len() as u32).to_be_bytes());
        bytes.extend_from_slice(claim.signature.as_bytes());
    }
    bytes
}

impl Evidence {
    /// Endorse two claims as this node. The caller must have checked both
    /// origins as libraries itself; see the module documentation.
    pub fn endorse(node: &Node, id: &str, claims: [Claim; 2]) -> Self {
        let signature = node.sign(Purpose::ConflictEndorsement, &endorsed(id, &claims));
        Self {
            v: VERSION,
            id: id.to_owned(),
            claims,
            endorser: node.id().to_string(),
            endorsement: hex(&signature),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("evidence encodes")
    }

    /// Check a marker value for `target`. `origin_ok` and `endorser_ok`
    /// decide which node IDs may take part.
    pub fn verify(
        target: &str,
        value: &[u8],
        origin_ok: impl Fn(&NodeId) -> bool,
        endorser_ok: impl Fn(&NodeId) -> bool,
    ) -> Result<Self, Rejected> {
        if value.len() > MAX_EVIDENCE_BYTES {
            return Err(Rejected::Size);
        }
        let version: VersionOnly =
            serde_json::from_slice(value).map_err(|_| Rejected::Malformed)?;
        if version.v != VERSION {
            return Err(Rejected::Version);
        }
        let evidence: Self = serde_json::from_slice(value).map_err(|_| Rejected::Malformed)?;
        if evidence.id != target || evidence.claims.iter().any(|c| c.manifest.id != target) {
            return Err(Rejected::Item);
        }
        if !evidence.claims.iter().all(Claim::well_formed) {
            return Err(Rejected::Malformed);
        }
        let [a, b] = &evidence.claims;
        let (origin_a, origin_b) = (a.origin()?, b.origin()?);
        for (claim, origin) in [(a, origin_a), (b, origin_b)] {
            claim
                .manifest
                .verify(origin, &claim.digest, &claim.signature)
                .map_err(|_| Rejected::Signature)?;
        }
        if origin_a == origin_b {
            return Err(Rejected::SameOrigin);
        }
        if unhex::<32>(&a.digest) == unhex::<32>(&b.digest) {
            return Err(Rejected::SameBytes);
        }
        if !origin_ok(&origin_a) || !origin_ok(&origin_b) {
            return Err(Rejected::Origin);
        }
        let endorser: NodeId = evidence.endorser.parse().map_err(|_| Rejected::Malformed)?;
        let signature =
            unhex::<SIGNATURE_BYTES>(&evidence.endorsement).ok_or(Rejected::Malformed)?;
        let message = endorsed(target, &evidence.claims);
        if !endorser_ok(&endorser)
            || !reader_node::verify(endorser, Purpose::ConflictEndorsement, &message, &signature)
        {
            return Err(Rejected::Endorsement);
        }
        Ok(evidence)
    }

    /// True when any of the first [`MAX_HEADS`] values is evidence for
    /// `target`. Pure and bounded, for commit-time guards.
    pub fn any<'a>(
        target: &str,
        values: impl IntoIterator<Item = &'a [u8]>,
        origin_ok: impl Fn(&NodeId) -> bool,
        endorser_ok: impl Fn(&NodeId) -> bool,
    ) -> bool {
        values
            .into_iter()
            .take(MAX_HEADS)
            .any(|v| Self::verify(target, v, &origin_ok, &endorser_ok).is_ok())
    }
}

#[derive(Deserialize)]
struct VersionOnly {
    v: u32,
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod tests;
