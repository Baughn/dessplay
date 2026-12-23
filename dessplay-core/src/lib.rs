//! DessPlay core: shared types, CRDT state, wire serialization, and ed2k
//! hashing. Pure logic — no networking, no I/O beyond hashing readers.
//!
//! See docs/design.md and docs/sync-state.md for the design this
//! implements.

#![deny(missing_docs)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]
#![deny(clippy::panic)]
#![deny(clippy::todo)]
#![deny(clippy::dbg_macro)]

pub mod ai;
pub mod compact;
pub mod derive;
pub mod episode_parse;
pub mod franchise;
pub mod hash;
pub mod local_copy;
pub mod lww;
pub mod net;
pub mod playlist;
pub mod series_identity;
pub mod series_order;
pub mod spoiler;
pub mod state;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod types;
pub mod wire;

pub use lww::{Lww, LwwCell, resolve, resolve_value};
pub use playlist::{NewPlaylistEntry, PlaylistEntry};
pub use series_order::ResolvedPlaylistFile;
pub use state::{
    CrdtOp, CrdtState, DepotCounter, FactoryDepotManifest, LwwMap, RoleClaim, StateSnapshot,
    StateView,
};
pub use types::*;
