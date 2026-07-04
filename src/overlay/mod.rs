//! ShadowPeer private-swarm overlay core.
//!
//! These modules implement the security-critical, transport-agnostic heart of the
//! browser private swarm (SRD §5.3–5.4, SDD §8): the piece-exchange protocol and its
//! validation, client-side piece hash verification, sender scoring/banning, and the
//! job state machine. They are pure logic with no I/O and no external dependencies, so
//! the same code can back the native bridge and a future wasm browser client, and can
//! be exhaustively unit-tested offline before any TURN/WebRTC transport exists.
//!
//! Nothing here ever touches the public swarm; it only reasons about pieces that are
//! already bound to trusted torrent metadata supplied by the coordinator.

pub mod bitfield;
pub mod layout;
pub mod sha1;
pub mod verify;

pub use bitfield::{Bitfield, BitfieldError};
pub use layout::{LayoutError, PieceLayout};
pub use verify::{BlockOutcome, PieceAssembler, PieceOutcome, PieceVerifier, VerifierError};
