//! Which catalog entries one caller may see. The web reader sees every
//! entry; a member sees only titles the identity rule leaves open (see
//! `crate::federation::gate`).
use super::contract::RpcFailure;
use crate::model::{Book, ProseFailure, ProsePublication};

/// One catalog entry about to be listed.
pub enum Listed<'a> {
    Comic(&'a Book),
    Publication(&'a ProsePublication),
    Failure(&'a ProseFailure),
}

/// The decision for one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    Show,
    /// Left out of a complete list: the title is quarantined.
    Hide,
    /// The whole list is not ready: a check is still missing. A complete
    /// list without the title would make a reader drop its cached copy.
    Wait,
}

pub fn everything(_: Listed<'_>) -> Listing {
    Listing::Show
}

/// Retryable: the title waits for an identity check.
pub fn identity_pending() -> RpcFailure {
    RpcFailure {
        code: "identity-pending".into(),
        message: "a library member has not been checked for this title yet".into(),
        retryable: true,
    }
}
