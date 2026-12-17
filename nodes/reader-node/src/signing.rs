//! Statements signed with the node identity key.
//!
//! The key stays inside the node. A caller names a [`Purpose`]; the signed
//! bytes start with that purpose's fixed domain string and a zero byte, so a
//! signature made for one purpose never verifies for another, and never as a
//! transport handshake.
use crate::NodeId;
use iroh::{SecretKey, Signature};

pub const SIGNATURE_BYTES: usize = Signature::LENGTH;

/// Each purpose is one statement shape. Add a variant, never reuse one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// An origin vouches for one offered library version (comics mirror).
    MirrorManifest,
    /// A library endorses one exact identity-conflict evidence pair.
    ConflictEndorsement,
}

impl Purpose {
    fn domain(self) -> &'static [u8] {
        match self {
            Self::MirrorManifest => b"rellure/reader-node/v1/mirror-manifest",
            Self::ConflictEndorsement => b"rellure/reader-node/v1/conflict-endorsement",
        }
    }
}

fn framed(purpose: Purpose, message: &[u8]) -> Vec<u8> {
    let domain = purpose.domain();
    let mut bytes = Vec::with_capacity(domain.len() + 1 + message.len());
    bytes.extend_from_slice(domain);
    bytes.push(0);
    bytes.extend_from_slice(message);
    bytes
}

pub(crate) fn sign(key: &SecretKey, purpose: Purpose, message: &[u8]) -> [u8; SIGNATURE_BYTES] {
    key.sign(&framed(purpose, message)).to_bytes()
}

/// True only when `signer`'s key signed exactly `message` for `purpose`.
/// Uses strict Ed25519 verification.
pub fn verify(
    signer: NodeId,
    purpose: Purpose,
    message: &[u8],
    signature: &[u8; SIGNATURE_BYTES],
) -> bool {
    signer
        .verify(&framed(purpose, message), &Signature::from_bytes(signature))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_binds_signer_purpose_and_message() {
        let key = SecretKey::generate();
        let other = SecretKey::generate();
        let signature = sign(&key, Purpose::MirrorManifest, b"manifest");
        assert!(verify(
            key.public(),
            Purpose::MirrorManifest,
            b"manifest",
            &signature
        ));
        assert!(!verify(
            key.public(),
            Purpose::MirrorManifest,
            b"manifesT",
            &signature
        ));
        assert!(!verify(
            other.public(),
            Purpose::MirrorManifest,
            b"manifest",
            &signature
        ));
        let endorsement = sign(&key, Purpose::ConflictEndorsement, b"manifest");
        assert!(!verify(
            key.public(),
            Purpose::MirrorManifest,
            b"manifest",
            &endorsement
        ));
        // The raw message signed without the domain does not verify.
        let raw = key.sign(b"manifest").to_bytes();
        assert!(!verify(
            key.public(),
            Purpose::MirrorManifest,
            b"manifest",
            &raw
        ));
    }
}
