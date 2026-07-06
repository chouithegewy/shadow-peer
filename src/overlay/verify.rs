//! Client-side piece verification (SRD-FR-025, SDD §8).
//!
//! A browser peer must never mark a piece present until the full piece hash matches the
//! hash in trusted torrent metadata. Two pieces cooperate:
//!
//! - [`PieceAssembler`] accumulates blocks (which may arrive out of order or duplicated)
//!   into a single piece buffer, rejecting anything outside the piece bounds.
//! - [`PieceVerifier`] holds the trusted per-piece hashes and confirms a completed piece
//!   buffer against them.
//!
//! Keeping assembly and verification separate lets each be tested in isolation; the
//! `assemble_then_verify` tests show them composed the way a peer would use them.

use super::layout::PieceLayout;
use super::sha1::sha1;

/// Trusted per-piece hashes plus the geometry they describe.
#[derive(Clone, Debug)]
pub struct PieceVerifier {
    layout: PieceLayout,
    hashes: Vec<[u8; 20]>,
}

/// Reason a verifier cannot be constructed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifierError {
    /// The number of hashes did not match the layout's piece count.
    HashCountMismatch { expected: usize, got: usize },
}

/// Result of checking a completed piece buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PieceOutcome {
    /// Bytes hash to the trusted piece hash.
    Verified,
    /// Bytes are the right length but hash to something else.
    HashMismatch,
    /// Buffer length did not equal the piece's expected size.
    WrongLength { expected: usize, got: usize },
    /// No such piece index in this torrent.
    UnknownPiece,
}

impl PieceVerifier {
    /// Build from a layout and one 20-byte hash per piece.
    pub fn new(layout: PieceLayout, hashes: Vec<[u8; 20]>) -> Result<Self, VerifierError> {
        let expected = layout.piece_count();
        if hashes.len() != expected {
            return Err(VerifierError::HashCountMismatch {
                expected,
                got: hashes.len(),
            });
        }
        Ok(Self { layout, hashes })
    }

    /// Check a fully assembled piece buffer against its trusted hash.
    pub fn verify_piece(&self, index: usize, bytes: &[u8]) -> PieceOutcome {
        let Some(expected_size) = self.layout.piece_size(index) else {
            return PieceOutcome::UnknownPiece;
        };
        if bytes.len() as u64 != expected_size {
            return PieceOutcome::WrongLength {
                expected: expected_size as usize,
                got: bytes.len(),
            };
        }
        if sha1(bytes) == self.hashes[index] {
            PieceOutcome::Verified
        } else {
            PieceOutcome::HashMismatch
        }
    }
}

/// Accumulates blocks of a single piece into one buffer.
pub struct PieceAssembler {
    buf: Vec<u8>,
    covered: Vec<bool>,
    filled: usize,
}

/// Result of offering a block to an assembler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockOutcome {
    /// Block stored. `complete` is true once every byte of the piece is present.
    Accepted { complete: bool },
    /// Block was empty or fell outside the piece bounds; nothing was stored.
    OutOfBounds,
}

impl PieceAssembler {
    /// A fresh assembler for a piece of `size` bytes.
    pub fn new(size: usize) -> Self {
        Self {
            buf: vec![0u8; size],
            covered: vec![false; size],
            filled: 0,
        }
    }

    /// Store `bytes` at `offset`. Idempotent for repeated/overlapping blocks.
    pub fn add_block(&mut self, offset: usize, bytes: &[u8]) -> BlockOutcome {
        if bytes.is_empty() {
            return BlockOutcome::OutOfBounds;
        }
        let Some(end) = offset.checked_add(bytes.len()) else {
            return BlockOutcome::OutOfBounds;
        };
        if end > self.buf.len() {
            return BlockOutcome::OutOfBounds;
        }

        for (index, byte) in bytes.iter().enumerate() {
            let position = offset + index;
            self.buf[position] = *byte;
            if !self.covered[position] {
                self.covered[position] = true;
                self.filled += 1;
            }
        }

        BlockOutcome::Accepted {
            complete: self.is_complete(),
        }
    }

    /// Whether every byte of the piece has been received.
    pub fn is_complete(&self) -> bool {
        self.filled == self.buf.len()
    }

    /// The assembled bytes, or `None` if not yet complete.
    pub fn into_bytes(self) -> Option<Vec<u8>> {
        if self.is_complete() {
            Some(self.buf)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A 10-byte torrent in 4-byte pieces: sizes [4, 4, 2] holding "WXYZ", "wxyz", "CC".
    fn verifier() -> PieceVerifier {
        let layout = PieceLayout::new(4, 10).unwrap();
        let hashes = vec![sha1(b"WXYZ"), sha1(b"wxyz"), sha1(b"CC")];
        PieceVerifier::new(layout, hashes).unwrap()
    }

    #[test]
    fn new_rejects_wrong_hash_count() {
        let layout = PieceLayout::new(4, 10).unwrap(); // 3 pieces
        let err = PieceVerifier::new(layout, vec![[0u8; 20], [0u8; 20]]).unwrap_err();
        assert_eq!(
            err,
            VerifierError::HashCountMismatch {
                expected: 3,
                got: 2
            }
        );
    }

    #[test]
    fn verifies_correct_piece() {
        assert_eq!(verifier().verify_piece(0, b"WXYZ"), PieceOutcome::Verified);
        assert_eq!(verifier().verify_piece(2, b"CC"), PieceOutcome::Verified);
    }

    #[test]
    fn rejects_corrupt_piece() {
        assert_eq!(
            verifier().verify_piece(0, b"WXYo"),
            PieceOutcome::HashMismatch
        );
    }

    #[test]
    fn rejects_wrong_length_piece() {
        assert_eq!(
            verifier().verify_piece(0, b"WXY"),
            PieceOutcome::WrongLength {
                expected: 4,
                got: 3
            }
        );
    }

    #[test]
    fn rejects_unknown_piece_index() {
        assert_eq!(
            verifier().verify_piece(3, b"CC"),
            PieceOutcome::UnknownPiece
        );
    }

    #[test]
    fn assembles_out_of_order_blocks() {
        let mut assembler = PieceAssembler::new(4);
        assert_eq!(
            assembler.add_block(2, b"YZ"),
            BlockOutcome::Accepted { complete: false }
        );
        assert!(!assembler.is_complete());
        assert_eq!(
            assembler.add_block(0, b"WX"),
            BlockOutcome::Accepted { complete: true }
        );
        assert_eq!(assembler.into_bytes(), Some(b"WXYZ".to_vec()));
    }

    #[test]
    fn rejects_out_of_bounds_block() {
        let mut assembler = PieceAssembler::new(4);
        assert_eq!(assembler.add_block(3, b"YZ"), BlockOutcome::OutOfBounds);
        assert_eq!(assembler.add_block(0, b""), BlockOutcome::OutOfBounds);
        assert!(!assembler.is_complete());
    }

    #[test]
    fn duplicate_blocks_do_not_overcount() {
        let mut assembler = PieceAssembler::new(4);
        assert_eq!(
            assembler.add_block(0, b"WX"),
            BlockOutcome::Accepted { complete: false }
        );
        assert_eq!(
            assembler.add_block(0, b"WX"),
            BlockOutcome::Accepted { complete: false }
        );
        assert!(!assembler.is_complete());
    }

    #[test]
    fn overlapping_blocks_fill_only_new_positions() {
        let mut assembler = PieceAssembler::new(4);
        assert_eq!(
            assembler.add_block(0, b"WXY"),
            BlockOutcome::Accepted { complete: false }
        );
        assert_eq!(
            assembler.add_block(2, b"YZ"),
            BlockOutcome::Accepted { complete: true }
        );
        assert_eq!(assembler.into_bytes(), Some(b"WXYZ".to_vec()));
    }

    #[test]
    fn assemble_then_verify_accepts_good_piece() {
        let mut assembler = PieceAssembler::new(4);
        assembler.add_block(0, b"WX");
        assembler.add_block(2, b"YZ");
        let bytes = assembler.into_bytes().unwrap();
        assert_eq!(verifier().verify_piece(0, &bytes), PieceOutcome::Verified);
    }

    #[test]
    fn assemble_then_verify_rejects_bad_piece() {
        let mut assembler = PieceAssembler::new(4);
        assembler.add_block(0, b"XX"); // wrong bytes
        assembler.add_block(2, b"YZ");
        let bytes = assembler.into_bytes().unwrap();
        assert_eq!(
            verifier().verify_piece(0, &bytes),
            PieceOutcome::HashMismatch
        );
    }
}
