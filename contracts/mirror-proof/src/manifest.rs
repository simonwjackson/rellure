//! Origin proof for one offered version.
//!
//! The origin node signs the whole manifest of its own file: origin, ID,
//! kind, display name, size, modification time, generation and digest, under
//! [`reader_node::Purpose::MirrorManifest`]. A relay keeps the proof and
//! returns it unchanged, so a receiver can check the origin's statement
//! while the origin is offline.
use crate::{hex, unhex};
use reader_node::{Node, NodeId, Purpose, SIGNATURE_BYTES};
use serde::{Deserialize, Serialize};

/// Every signed field except the digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub origin: String,
    pub id: String,
    /// The storage extension, for example `cbz`.
    pub kind: String,
    pub name: String,
    pub bytes: u64,
    pub modified_secs: i64,
    pub modified_nanos: u32,
    pub generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    /// blake3 of the content, 64 hex characters.
    pub digest: String,
    /// Ed25519 signature by the origin node, 128 hex characters.
    pub signature: String,
}

/// Why a proof does not vouch for a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    Origin,
    Digest,
    /// The offered entry names a different digest than the proof.
    Mismatch,
    Encoding,
    Signature,
}

impl Manifest {
    /// Every signed field, each with a fixed width or a u32 length prefix,
    /// so no two different manifests encode to the same bytes.
    pub fn encode(&self, digest: &str) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(256);
        for text in [
            self.origin.as_str(),
            self.id.as_str(),
            self.kind.as_str(),
            self.name.as_str(),
            self.generation.as_str(),
            digest,
        ] {
            bytes.extend_from_slice(&(text.len() as u32).to_be_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
        bytes.extend_from_slice(&self.bytes.to_be_bytes());
        bytes.extend_from_slice(&self.modified_secs.to_be_bytes());
        bytes.extend_from_slice(&self.modified_nanos.to_be_bytes());
        bytes
    }

    /// Sign one of this node's own files. The caller must pass a manifest
    /// it resolved itself, never a peer's metadata.
    pub fn sign(&self, node: &Node, digest: &str) -> Proof {
        debug_assert_eq!(self.origin, node.id().to_string());
        let signature = node.sign(Purpose::MirrorManifest, &self.encode(digest));
        Proof {
            digest: digest.to_owned(),
            signature: hex(&signature),
        }
    }

    /// Ok only when `self.origin` signed exactly this manifest with
    /// `proof.digest`, given in canonical lowercase hex. `offered` is a
    /// digest the offer itself named, which must agree.
    pub fn check(&self, offered: Option<&str>, proof: &Proof) -> Result<NodeId, Invalid> {
        let origin: NodeId = self.origin.parse().map_err(|_| Invalid::Origin)?;
        if !canonical_digest(&proof.digest) {
            return Err(Invalid::Digest);
        }
        if offered.is_some_and(|d| d != proof.digest) {
            return Err(Invalid::Mismatch);
        }
        self.verify(origin, &proof.digest, &proof.signature)?;
        Ok(origin)
    }

    /// The signature check alone, for a digest in any hex case.
    pub(crate) fn verify(
        &self,
        origin: NodeId,
        digest: &str,
        signature: &str,
    ) -> Result<(), Invalid> {
        let signature = unhex::<SIGNATURE_BYTES>(signature).ok_or(Invalid::Encoding)?;
        let message = self.encode(digest);
        if !reader_node::verify(origin, Purpose::MirrorManifest, &message, &signature) {
            return Err(Invalid::Signature);
        }
        Ok(())
    }
}

/// 64 lowercase hex characters.
pub fn canonical_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
