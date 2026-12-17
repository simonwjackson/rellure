//! Origin proof for one offered version.
//!
//! The origin node signs the whole manifest of its own original: origin, ID,
//! kind, display name, size, modification time, generation and digest. The
//! signature uses the node identity key under
//! [`reader_node::Purpose::MirrorManifest`]. A relay stores the proof next to
//! its copy and returns it unchanged, so a receiver can check the origin's
//! statement while the origin is offline. A relay cannot make a proof for an
//! origin, and cannot change any signed field without breaking it.
//!
//! The signed form and the checks live in the shared `mirror-proof` crate,
//! which the reader uses too; this module adapts [`Entry`] to it.
//!
//! The proof travels as the body of the `digest/<id>` reply and lives as
//! `proof.json` inside the version folder of a held copy.
use super::Entry;
use anyhow::Result;
pub use mirror_proof::{Claim, Invalid, Manifest, Proof};
use reader_node::{Member, Node};
use std::path::Path;

/// The receiver refuses a larger `digest/` reply before reading it.
pub const MAX_PROOF_BYTES: u64 = 1024;
/// File name of a held copy's proof inside its version folder.
pub const FILE: &str = "proof.json";

/// What a peer's `digest/` reply says about one offered version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proven {
    /// The origin, a current member, signed exactly this entry.
    Valid(Proof),
    /// The claimed origin is not a member of the group. Ask nothing.
    Stranger,
    /// The reply does not vouch for the entry.
    Invalid(Invalid),
    /// The peer holds no proof for this generation (404 or 409).
    Missing,
}

/// Only a current member, online or not, may be the origin of a version.
/// A removed or never-admitted node is refused even with a valid signature.
pub fn is_member(members: &[Member], entry: &Entry) -> bool {
    members.iter().any(|m| m.id.to_string() == entry.origin)
}

/// Parse and check the body of a 200 `digest/` reply for `entry`. The
/// caller checks [`is_member`] first and bounds the body by
/// [`MAX_PROOF_BYTES`].
pub fn judge(entry: &Entry, reply: &[u8]) -> Proven {
    if reply.len() as u64 > MAX_PROOF_BYTES {
        return Proven::Invalid(Invalid::Encoding);
    }
    let Ok(offered) = serde_json::from_slice::<Proof>(reply) else {
        return Proven::Invalid(Invalid::Encoding);
    };
    match check(entry, &offered) {
        Ok(()) => Proven::Valid(offered),
        Err(reason) => Proven::Invalid(reason),
    }
}

/// Sign the manifest of one of this node's own originals. The caller must
/// pass an entry it resolved from its own catalog, never a peer's metadata.
pub fn sign(node: &Node, entry: &Entry, digest: &str) -> Proof {
    manifest(entry).sign(node, digest)
}

/// Ok only when `entry.origin` signed exactly this entry with this digest.
/// Membership of the origin is the caller's check.
pub fn check(entry: &Entry, proof: &Proof) -> Result<(), Invalid> {
    manifest(entry)
        .check(entry.digest.as_deref(), proof)
        .map(|_| ())
}

/// The signed fields of an entry, in the shared form.
pub fn manifest(entry: &Entry) -> Manifest {
    Manifest {
        origin: entry.origin.clone(),
        id: entry.id.clone(),
        kind: entry.kind.extension().to_owned(),
        name: entry.name.clone(),
        bytes: entry.bytes,
        modified_secs: entry.modified_secs,
        modified_nanos: entry.modified_nanos,
        generation: entry.generation.clone(),
    }
}

/// An origin's proof of `entry` as one claim of conflict evidence.
pub fn claim(entry: &Entry, proof: &Proof) -> Claim {
    Claim {
        manifest: manifest(entry),
        digest: proof.digest.clone(),
        signature: proof.signature.clone(),
    }
}

/// Write `proof.json` into a version folder.
pub fn save(dir: &Path, proof: &Proof) -> Result<()> {
    crate::storage::write_json_atomically(&dir.join(FILE), proof)
}

/// The stored proof of a version folder, if it parses. Call [`check`]
/// before trusting it.
pub fn load(dir: &Path) -> Option<Proof> {
    let bytes = std::fs::read(dir.join(FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
#[path = "proof_tests.rs"]
mod tests;
