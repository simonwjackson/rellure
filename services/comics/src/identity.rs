//! Item identity across libraries (review P0 on M2b).
//!
//! An item ID is a hash of the path relative to the library root. Two
//! servers that hold different files at the same relative path therefore
//! share one ID, and so one progress key. This module finds those
//! collisions and decides, per ID, which progress heads may reach this
//! server's reading place. It never rewrites an ID or a key and never
//! deletes a record: a held or quarantined head stays in the node.
//!
//! Members are classified by the mirror pass (see `mirror::fetch`):
//! - a library member offers a complete, checked index;
//! - a reader answers [`comics_rpc::MIRROR_ROLE_PATH`] with
//!   [`comics_rpc::READER_ROLE`];
//! - every other member is unverified. A 404 is not proof: a server from
//!   before the mirror answers 404 too.
//!
//! [`state::access`] is the rule. The bridge applies it before it projects
//! or publishes progress.
pub mod content;
pub mod registry;
pub mod staging;
pub mod state;
pub mod titles;
