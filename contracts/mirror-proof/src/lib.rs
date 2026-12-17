//! Signed statements about library files, shared by the server and the
//! reader. Nothing here does I/O, so the checks can run under a lock.
//!
//! - [`manifest`]: an origin's proof for one version of one item.
//! - [`evidence`]: an identity-conflict marker: two origin proofs for one
//!   item ID with different bytes, endorsed by a known library.
pub mod evidence;
pub mod manifest;

pub use evidence::{Claim, Evidence, Rejected};
pub use manifest::{Invalid, Manifest, Proof};

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decode hex of exactly `N` bytes. Either case is accepted, so callers
/// compare decoded bytes, never spellings.
pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0; N];
    for (i, pair) in text.as_bytes().chunks(2).enumerate() {
        out[i] = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}
