//! Piece bitfield: which pieces a peer claims to hold.
//!
//! Wire layout follows the BitTorrent convention: piece 0 is the most-significant bit
//! of byte 0, piece 7 the least-significant bit of byte 0, and so on. Trailing spare
//! bits in the final byte MUST be zero; a bitfield that sets them is rejected, matching
//! BEP 3, so a peer cannot smuggle out-of-range claims.

/// A fixed-length set of piece-present bits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitfield {
    bits: Vec<u8>,
    len: usize,
}

/// Reasons a byte-encoded bitfield can be rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BitfieldError {
    /// The byte slice was not `ceil(num_pieces / 8)` bytes long.
    WrongByteLength { expected: usize, got: usize },
    /// Trailing spare bits in the final byte were set.
    SpareBitsSet,
}

impl Bitfield {
    /// A bitfield for `num_pieces` pieces with none present.
    pub fn with_len(num_pieces: usize) -> Self {
        Self {
            bits: vec![0u8; num_pieces.div_ceil(8)],
            len: num_pieces,
        }
    }

    /// Number of pieces this bitfield can describe.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether this bitfield describes zero pieces.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether piece `index` is marked present. Out-of-range indices are `false`.
    pub fn get(&self, index: usize) -> bool {
        if index >= self.len {
            return false;
        }
        self.bits[index / 8] & mask(index) != 0
    }

    /// Mark piece `index` present. Returns `false` (and does nothing) if out of range.
    pub fn set(&mut self, index: usize) -> bool {
        if index >= self.len {
            return false;
        }
        self.bits[index / 8] |= mask(index);
        true
    }

    /// How many pieces are marked present.
    ///
    /// Spare bits are never set (`set` rejects out-of-range indices and `from_bytes`
    /// rejects set spare bits), so summing all set bits counts only real pieces.
    pub fn count_ones(&self) -> usize {
        self.bits
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum()
    }

    /// Whether every piece is marked present.
    pub fn is_complete(&self) -> bool {
        self.count_ones() == self.len
    }

    /// Encode to the wire byte layout (`ceil(len / 8)` bytes).
    pub fn to_bytes(&self) -> Vec<u8> {
        self.bits.clone()
    }

    /// Decode from the wire byte layout, validating length and spare bits.
    pub fn from_bytes(bytes: &[u8], num_pieces: usize) -> Result<Self, BitfieldError> {
        let expected = num_pieces.div_ceil(8);
        if bytes.len() != expected {
            return Err(BitfieldError::WrongByteLength {
                expected,
                got: bytes.len(),
            });
        }

        let used_in_last = num_pieces % 8;
        if used_in_last != 0 {
            let spare_mask = 0xFFu8 >> used_in_last;
            if bytes[expected - 1] & spare_mask != 0 {
                return Err(BitfieldError::SpareBitsSet);
            }
        }

        Ok(Self {
            bits: bytes.to_vec(),
            len: num_pieces,
        })
    }
}

/// Bit mask selecting `index`'s position within its byte (piece 0 = most-significant).
fn mask(index: usize) -> u8 {
    0x80 >> (index % 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_len_starts_empty() {
        let bf = Bitfield::with_len(10);
        assert_eq!(bf.len(), 10);
        assert_eq!(bf.count_ones(), 0);
        assert!(!bf.get(3));
        assert!(!bf.is_complete());
    }

    #[test]
    fn set_marks_piece_present() {
        let mut bf = Bitfield::with_len(10);
        assert!(bf.set(3));
        assert!(bf.get(3));
        assert!(!bf.get(4));
        assert_eq!(bf.count_ones(), 1);
    }

    #[test]
    fn set_out_of_range_is_rejected() {
        let mut bf = Bitfield::with_len(10);
        assert!(!bf.set(10));
        assert!(!bf.get(10));
        assert_eq!(bf.count_ones(), 0);
    }

    #[test]
    fn piece_zero_is_high_bit_of_first_byte() {
        let mut bf = Bitfield::with_len(8);
        bf.set(0);
        assert_eq!(bf.to_bytes(), vec![0b1000_0000]);
        bf.set(7);
        assert_eq!(bf.to_bytes(), vec![0b1000_0001]);
    }

    #[test]
    fn roundtrips_through_bytes() {
        let mut bf = Bitfield::with_len(20);
        for index in [0usize, 5, 13, 19] {
            bf.set(index);
        }
        let bytes = bf.to_bytes();
        assert_eq!(bytes.len(), 3); // ceil(20 / 8)
        let restored = Bitfield::from_bytes(&bytes, 20).unwrap();
        assert_eq!(restored, bf);
    }

    #[test]
    fn from_bytes_rejects_wrong_length() {
        let err = Bitfield::from_bytes(&[0x00], 20).unwrap_err();
        assert_eq!(
            err,
            BitfieldError::WrongByteLength {
                expected: 3,
                got: 1
            }
        );
    }

    #[test]
    fn from_bytes_rejects_set_spare_bits() {
        // 10 pieces => 2 bytes; bits 10..16 are spare and must be zero.
        let err = Bitfield::from_bytes(&[0xFF, 0b0011_1111], 10).unwrap_err();
        assert_eq!(err, BitfieldError::SpareBitsSet);
    }

    #[test]
    fn is_complete_when_all_set() {
        let mut bf = Bitfield::with_len(3);
        bf.set(0);
        bf.set(1);
        bf.set(2);
        assert!(bf.is_complete());
    }
}
