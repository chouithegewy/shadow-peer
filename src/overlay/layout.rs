//! Piece geometry shared by protocol validation and piece verification.
//!
//! A torrent is a byte stream of `total_length` split into fixed-size pieces of
//! `piece_length`; the final piece is short when the total is not a multiple. Both the
//! overlay protocol (bounds-checking `request`/`block` messages) and the verifier
//! (sizing the buffer for a piece) reason about the same geometry, so it lives here.

/// Fixed piece geometry for one torrent/job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PieceLayout {
    piece_length: u64,
    total_length: u64,
}

/// Reasons a layout is invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// `piece_length` was zero.
    ZeroPieceLength,
}

impl PieceLayout {
    /// Build a layout, rejecting a zero piece length.
    pub fn new(piece_length: u64, total_length: u64) -> Result<Self, LayoutError> {
        if piece_length == 0 {
            return Err(LayoutError::ZeroPieceLength);
        }
        Ok(Self {
            piece_length,
            total_length,
        })
    }

    /// Configured piece length in bytes.
    pub fn piece_length(&self) -> u64 {
        self.piece_length
    }

    /// Total content length in bytes.
    pub fn total_length(&self) -> u64 {
        self.total_length
    }

    /// Number of pieces (the last one may be short).
    pub fn piece_count(&self) -> usize {
        self.total_length.div_ceil(self.piece_length) as usize
    }

    /// Size in bytes of piece `index`, or `None` if out of range.
    pub fn piece_size(&self, index: usize) -> Option<u64> {
        let count = self.piece_count();
        if index >= count {
            return None;
        }
        if index + 1 == count {
            let remainder = self.total_length % self.piece_length;
            Some(if remainder == 0 {
                self.piece_length
            } else {
                remainder
            })
        } else {
            Some(self.piece_length)
        }
    }

    /// Whether `[offset, offset + length)` is a non-empty range inside piece `index`.
    pub fn block_in_bounds(&self, index: usize, offset: u64, length: u64) -> bool {
        if length == 0 {
            return false;
        }
        let Some(size) = self.piece_size(index) else {
            return false;
        };
        match offset.checked_add(length) {
            Some(end) => end <= size,
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_piece_length() {
        assert_eq!(PieceLayout::new(0, 100), Err(LayoutError::ZeroPieceLength));
    }

    #[test]
    fn counts_pieces_with_short_final_piece() {
        let layout = PieceLayout::new(10, 25).unwrap();
        assert_eq!(layout.piece_count(), 3);
        assert_eq!(layout.piece_size(0), Some(10));
        assert_eq!(layout.piece_size(2), Some(5));
        assert_eq!(layout.piece_size(3), None);
    }

    #[test]
    fn exact_multiple_has_full_final_piece() {
        let layout = PieceLayout::new(10, 20).unwrap();
        assert_eq!(layout.piece_count(), 2);
        assert_eq!(layout.piece_size(1), Some(10));
    }

    #[test]
    fn empty_content_has_no_pieces() {
        let layout = PieceLayout::new(10, 0).unwrap();
        assert_eq!(layout.piece_count(), 0);
        assert_eq!(layout.piece_size(0), None);
    }

    #[test]
    fn block_bounds_respect_short_final_piece() {
        let layout = PieceLayout::new(10, 25).unwrap();
        // Final piece (index 2) is 5 bytes.
        assert!(layout.block_in_bounds(2, 0, 5));
        assert!(layout.block_in_bounds(2, 3, 2));
        assert!(!layout.block_in_bounds(2, 0, 6)); // past end
        assert!(!layout.block_in_bounds(2, 4, 2)); // past end
        assert!(!layout.block_in_bounds(2, 0, 0)); // empty
        assert!(!layout.block_in_bounds(3, 0, 1)); // no such piece
    }

    #[test]
    fn block_bounds_reject_offset_length_overflow() {
        let layout = PieceLayout::new(10, 25).unwrap();
        assert!(!layout.block_in_bounds(0, u64::MAX, 1));
    }
}
