//! One Node per private data directory. Run on the server's Tokio runtime or
//! the library worker's continuously driven Tokio runtime (enable_all); never
//! block the UI or a runtime thread. Disk commits run on the blocking pool.
//! Keep the Node alive (share via Arc); dropping it stops its sessions.
//! Errors are io::Error: InvalidInput for invalid transitions, PermissionDenied
//! outside the group, NotConnected offline, filesystem errors unchanged.
//!
//! Pairing: send `requester.identity()` over the trusted introduction channel
//! to `host.introduce`. Give only `host.id()` back to `requester.ask`. Compare
//! codes and call `host.admit` with the exact `Waiting` snapshot. Watch `GroupChanged`
//! and check `join_state()` on the requester. Requests, approvals and membership
//! persist; the introduction channel carries no group data. A concurrent
//! removal takes priority over a rename for access until a new admission.
//!
//! Sessions are accepted automatically. `connect` waits for either direction;
//! `accept` yields individual streams. Sync runs even without an accept loop.
//! Updates serialize at the store lock, not future creation. Await sequentially
//! for program order. Cancellation after submission may still commit. Failed
//! remote commits close the session; the next sync uses durable heads only.
mod clock;
mod network;
mod node;
mod pairing;
mod records;
mod signing;
mod state;
mod sync;

pub use iroh::EndpointId as NodeId;
pub use network::{InMemoryNetwork, NetworkConfig, Stream};
pub use node::{Channel, Incoming, Node};
pub use records::{Key, Record, Version};
pub use signing::{verify, Purpose, SIGNATURE_BYTES};
pub use state::{Event, JoinState, Member, Waiting};
