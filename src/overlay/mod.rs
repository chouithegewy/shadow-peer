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
//!
//! # Example: receive, validate, verify, and score a piece
//!
//! ```
//! use wasm_router::overlay::{
//!     Envelope, Event, OverlayMessage, PieceAssembler, PieceLayout, PieceOutcome,
//!     PiecePolicy, PieceVerifier, Scoreboard,
//! };
//! use wasm_router::overlay::sha1::sha1;
//!
//! // A one-piece, 3-byte torrent whose only piece hashes to sha1("abc").
//! let layout = PieceLayout::new(3, 3).unwrap();
//! let verifier = PieceVerifier::new(layout, vec![sha1(b"abc")]).unwrap();
//! let policy = PiecePolicy { job_id: "job1".into(), layout, max_block_length: 16384 };
//!
//! // A peer sends the whole piece as one block; it survives a wire round-trip...
//! let sent = Envelope {
//!     job_id: "job1".into(),
//!     message_id: "m1".into(),
//!     message: OverlayMessage::Block { piece: 0, offset: 0, data: b"abc".to_vec() },
//! };
//! let received = Envelope::decode(&sent.encode()).unwrap();
//! assert_eq!(received, sent);
//!
//! // ...is in-policy...
//! policy.validate(&received).unwrap();
//!
//! // ...assembles and verifies against trusted metadata...
//! let OverlayMessage::Block { piece, offset, data } = received.message else { unreachable!() };
//! let mut assembler = PieceAssembler::new(layout.piece_size(piece as usize).unwrap() as usize);
//! assembler.add_block(offset as usize, &data);
//! let bytes = assembler.into_bytes().unwrap();
//! assert_eq!(verifier.verify_piece(piece as usize, &bytes), PieceOutcome::Verified);
//!
//! // ...and the honest sender is rewarded rather than banned.
//! let mut board = Scoreboard::with_defaults();
//! assert!(!board.record("peerA", Event::ValidPiece, 0));
//! ```

pub mod base64;
pub mod bitfield;
pub mod hmac;
pub mod job;
pub mod layout;
pub mod protocol;
pub mod score;
pub mod sha1;
pub mod turn;
pub mod verify;

pub use bitfield::{Bitfield, BitfieldError};
pub use job::{InvalidTransition, JobState};
pub use layout::{LayoutError, PieceLayout};
pub use protocol::{DecodeError, Envelope, OverlayMessage, PiecePolicy, ProtocolError};
pub use score::{Event, ScoreConfig, Scoreboard};
pub use turn::{TurnCredential, TurnError};
pub use verify::{BlockOutcome, PieceAssembler, PieceOutcome, PieceVerifier, VerifierError};
