//! Browser overlay piece-exchange protocol (SRD-FR-023..027, SDD §8).
//!
//! Peers exchange `bitfield`, `have`, `want`, `request`, `block`, `cancel`, and `error`
//! messages inside an envelope carrying the job id and a message id. This module owns
//! three concerns:
//!
//! - the message model ([`OverlayMessage`], [`Envelope`]);
//! - a compact, self-describing binary wire codec (resolving SDD open decision #4 in
//!   favour of binary: block payloads carry no base64 overhead, and the decoder is
//!   bounds-checked so untrusted bytes can never panic or over-allocate);
//! - policy [`PiecePolicy::validate`], which rejects anything an honest peer bound to
//!   trusted torrent metadata could never send — wrong job, out-of-range piece, block
//!   outside the piece, oversized block, empty interest, or a mismatched bitfield.
//!
//! Encoding and validation are independent: a message can be well-formed on the wire yet
//! violate policy. Callers decode first, then validate against the job's policy.

use super::bitfield::{Bitfield, BitfieldError};
use super::layout::PieceLayout;

const TAG_BITFIELD: u8 = 1;
const TAG_HAVE: u8 = 2;
const TAG_WANT: u8 = 3;
const TAG_REQUEST: u8 = 4;
const TAG_BLOCK: u8 = 5;
const TAG_CANCEL: u8 = 6;
const TAG_ERROR: u8 = 7;

/// A single overlay message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayMessage {
    /// Which pieces the sender holds (sent on channel open and resync).
    Bitfield(Bitfield),
    /// The sender just verified and now holds `piece`.
    Have { piece: u32 },
    /// Advisory interest in these pieces.
    Want { pieces: Vec<u32> },
    /// Please send this block.
    Request {
        piece: u32,
        offset: u32,
        length: u32,
    },
    /// Here is a block of data.
    Block {
        piece: u32,
        offset: u32,
        data: Vec<u8>,
    },
    /// Cancel a previously requested block.
    Cancel {
        piece: u32,
        offset: u32,
        length: u32,
    },
    /// A protocol-level error, kept free of sensitive detail.
    Error { code: String, message: String },
}

/// An overlay message with its routing envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub job_id: String,
    pub message_id: String,
    pub message: OverlayMessage,
}

/// Why decoding raw bytes failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Ran out of bytes mid-field.
    Truncated,
    /// Unrecognized message type tag.
    UnknownType(u8),
    /// A length-prefixed string was not valid UTF-8.
    BadUtf8,
    /// Extra bytes remained after a complete message.
    TrailingBytes,
    /// The embedded bitfield was itself invalid.
    BadBitfield(BitfieldError),
}

/// Per-job limits an incoming message is validated against.
#[derive(Clone, Debug)]
pub struct PiecePolicy {
    pub job_id: String,
    pub layout: PieceLayout,
    pub max_block_length: u32,
}

/// Why a well-formed message violates policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    /// Envelope job id did not match the policy's job.
    JobMismatch,
    /// A referenced piece index does not exist in this torrent.
    PieceOutOfRange { piece: u32 },
    /// A block's `[offset, offset+length)` falls outside its piece.
    BlockOutOfBounds {
        piece: u32,
        offset: u32,
        length: u64,
    },
    /// A block/request length exceeds the negotiated maximum.
    BlockTooLarge { length: u64, max: u32 },
    /// A `want` carried no pieces.
    EmptyWant,
    /// A `bitfield`'s length did not match the torrent's piece count.
    BitfieldLengthMismatch { expected: usize, got: usize },
    /// An `error` message carried an empty code.
    EmptyErrorCode,
}

impl Envelope {
    /// Encode to the binary wire format.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        push_string(&mut out, &self.job_id);
        push_string(&mut out, &self.message_id);
        match &self.message {
            OverlayMessage::Bitfield(bitfield) => {
                out.push(TAG_BITFIELD);
                out.extend_from_slice(&(bitfield.len() as u32).to_be_bytes());
                out.extend_from_slice(&bitfield.to_bytes());
            }
            OverlayMessage::Have { piece } => {
                out.push(TAG_HAVE);
                out.extend_from_slice(&piece.to_be_bytes());
            }
            OverlayMessage::Want { pieces } => {
                out.push(TAG_WANT);
                out.extend_from_slice(&(pieces.len() as u32).to_be_bytes());
                for piece in pieces {
                    out.extend_from_slice(&piece.to_be_bytes());
                }
            }
            OverlayMessage::Request {
                piece,
                offset,
                length,
            } => {
                out.push(TAG_REQUEST);
                push_block_locator(&mut out, *piece, *offset, *length);
            }
            OverlayMessage::Block {
                piece,
                offset,
                data,
            } => {
                out.push(TAG_BLOCK);
                out.extend_from_slice(&piece.to_be_bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                out.extend_from_slice(data);
            }
            OverlayMessage::Cancel {
                piece,
                offset,
                length,
            } => {
                out.push(TAG_CANCEL);
                push_block_locator(&mut out, *piece, *offset, *length);
            }
            OverlayMessage::Error { code, message } => {
                out.push(TAG_ERROR);
                push_string(&mut out, code);
                push_string(&mut out, message);
            }
        }
        out
    }

    /// Decode from the binary wire format, bounds-checked and panic-free.
    pub fn decode(bytes: &[u8]) -> Result<Envelope, DecodeError> {
        let mut reader = Reader::new(bytes);
        let job_id = reader.read_string()?;
        let message_id = reader.read_string()?;
        let message = match reader.read_u8()? {
            TAG_BITFIELD => {
                let num_pieces = reader.read_u32()? as usize;
                let bytes = reader.read_bytes(num_pieces.div_ceil(8))?;
                Bitfield::from_bytes(bytes, num_pieces)
                    .map(OverlayMessage::Bitfield)
                    .map_err(DecodeError::BadBitfield)?
            }
            TAG_HAVE => OverlayMessage::Have {
                piece: reader.read_u32()?,
            },
            TAG_WANT => {
                let count = reader.read_u32()?;
                let mut pieces = Vec::new();
                for _ in 0..count {
                    pieces.push(reader.read_u32()?);
                }
                OverlayMessage::Want { pieces }
            }
            TAG_REQUEST => {
                let (piece, offset, length) = read_block_locator(&mut reader)?;
                OverlayMessage::Request {
                    piece,
                    offset,
                    length,
                }
            }
            TAG_BLOCK => {
                let piece = reader.read_u32()?;
                let offset = reader.read_u32()?;
                let data_len = reader.read_u32()? as usize;
                let data = reader.read_bytes(data_len)?.to_vec();
                OverlayMessage::Block {
                    piece,
                    offset,
                    data,
                }
            }
            TAG_CANCEL => {
                let (piece, offset, length) = read_block_locator(&mut reader)?;
                OverlayMessage::Cancel {
                    piece,
                    offset,
                    length,
                }
            }
            TAG_ERROR => OverlayMessage::Error {
                code: reader.read_string()?,
                message: reader.read_string()?,
            },
            other => return Err(DecodeError::UnknownType(other)),
        };

        if !reader.at_end() {
            return Err(DecodeError::TrailingBytes);
        }

        Ok(Envelope {
            job_id,
            message_id,
            message,
        })
    }
}

impl PiecePolicy {
    /// Accept only messages an honest peer bound to this job's metadata could send.
    pub fn validate(&self, envelope: &Envelope) -> Result<(), ProtocolError> {
        if envelope.job_id != self.job_id {
            return Err(ProtocolError::JobMismatch);
        }

        match &envelope.message {
            OverlayMessage::Bitfield(bitfield) => {
                let expected = self.layout.piece_count();
                if bitfield.len() != expected {
                    return Err(ProtocolError::BitfieldLengthMismatch {
                        expected,
                        got: bitfield.len(),
                    });
                }
            }
            OverlayMessage::Have { piece } => self.check_piece(*piece)?,
            OverlayMessage::Want { pieces } => {
                if pieces.is_empty() {
                    return Err(ProtocolError::EmptyWant);
                }
                for piece in pieces {
                    self.check_piece(*piece)?;
                }
            }
            OverlayMessage::Request {
                piece,
                offset,
                length,
            }
            | OverlayMessage::Cancel {
                piece,
                offset,
                length,
            } => self.check_block(*piece, *offset, *length as u64)?,
            OverlayMessage::Block {
                piece,
                offset,
                data,
            } => self.check_block(*piece, *offset, data.len() as u64)?,
            OverlayMessage::Error { code, .. } => {
                if code.is_empty() {
                    return Err(ProtocolError::EmptyErrorCode);
                }
            }
        }

        Ok(())
    }

    fn check_piece(&self, piece: u32) -> Result<(), ProtocolError> {
        if (piece as usize) < self.layout.piece_count() {
            Ok(())
        } else {
            Err(ProtocolError::PieceOutOfRange { piece })
        }
    }

    fn check_block(&self, piece: u32, offset: u32, length: u64) -> Result<(), ProtocolError> {
        if length > self.max_block_length as u64 {
            return Err(ProtocolError::BlockTooLarge {
                length,
                max: self.max_block_length,
            });
        }
        if !self
            .layout
            .block_in_bounds(piece as usize, offset as u64, length)
        {
            return Err(ProtocolError::BlockOutOfBounds {
                piece,
                offset,
                length,
            });
        }
        Ok(())
    }
}

fn push_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn push_block_locator(out: &mut Vec<u8>, piece: u32, offset: u32, length: u32) {
    out.extend_from_slice(&piece.to_be_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&length.to_be_bytes());
}

fn read_block_locator(reader: &mut Reader) -> Result<(u32, u32, u32), DecodeError> {
    Ok((reader.read_u32()?, reader.read_u32()?, reader.read_u32()?))
}

/// Bounds-checked cursor over untrusted bytes; never panics or over-allocates.
struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn at_end(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn read_u8(&mut self) -> Result<u8, DecodeError> {
        if self.remaining() < 1 {
            return Err(DecodeError::Truncated);
        }
        let byte = self.buf[self.pos];
        self.pos += 1;
        Ok(byte)
    }

    fn read_u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_be_bytes(self.read_array::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_be_bytes(self.read_array::<4>()?))
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut array = [0u8; N];
        array.copy_from_slice(self.read_bytes(N)?);
        Ok(array)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if self.remaining() < len {
            return Err(DecodeError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        let buf: &'a [u8] = self.buf;
        Ok(&buf[start..start + len])
    }

    fn read_string(&mut self) -> Result<String, DecodeError> {
        let len = self.read_u16()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::BadUtf8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> PiecePolicy {
        // 25 bytes in 10-byte pieces => 3 pieces of sizes [10, 10, 5].
        PiecePolicy {
            job_id: "job1".to_string(),
            layout: PieceLayout::new(10, 25).unwrap(),
            max_block_length: 8,
        }
    }

    fn env(message: OverlayMessage) -> Envelope {
        Envelope {
            job_id: "job1".to_string(),
            message_id: "m1".to_string(),
            message,
        }
    }

    // ---- codec ----

    fn roundtrip(message: OverlayMessage) {
        let original = env(message);
        let decoded = Envelope::decode(&original.encode()).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn roundtrips_all_message_types() {
        let mut bf = Bitfield::with_len(3);
        bf.set(1);
        roundtrip(OverlayMessage::Bitfield(bf));
        roundtrip(OverlayMessage::Have { piece: 2 });
        roundtrip(OverlayMessage::Want { pieces: vec![0, 2] });
        roundtrip(OverlayMessage::Request {
            piece: 1,
            offset: 0,
            length: 8,
        });
        roundtrip(OverlayMessage::Block {
            piece: 1,
            offset: 0,
            data: vec![1, 2, 3, 4],
        });
        roundtrip(OverlayMessage::Cancel {
            piece: 1,
            offset: 0,
            length: 8,
        });
        roundtrip(OverlayMessage::Error {
            code: "invalid_piece".to_string(),
            message: "bad".to_string(),
        });
    }

    #[test]
    fn decode_rejects_truncated_input() {
        let bytes = env(OverlayMessage::Request {
            piece: 1,
            offset: 0,
            length: 8,
        })
        .encode();
        let err = Envelope::decode(&bytes[..bytes.len() - 1]).unwrap_err();
        assert_eq!(err, DecodeError::Truncated);
    }

    #[test]
    fn decode_rejects_unknown_type() {
        // empty job id, empty message id, then an unknown tag byte.
        let err = Envelope::decode(&[0, 0, 0, 0, 99]).unwrap_err();
        assert_eq!(err, DecodeError::UnknownType(99));
    }

    #[test]
    fn decode_rejects_trailing_bytes() {
        let mut bytes = env(OverlayMessage::Have { piece: 5 }).encode();
        bytes.push(0xFF);
        let err = Envelope::decode(&bytes).unwrap_err();
        assert_eq!(err, DecodeError::TrailingBytes);
    }

    #[test]
    fn decode_rejects_bad_utf8_string() {
        // Job id length 1, then an invalid one-byte UTF-8 sequence.
        let err = Envelope::decode(&[0, 1, 0xFF]).unwrap_err();
        assert_eq!(err, DecodeError::BadUtf8);
    }

    #[test]
    fn decode_rejects_bitfield_with_set_spare_bits() {
        // Empty job id, empty message id, bitfield tag, 10 pieces, then the two
        // bitfield bytes. For 10 pieces, the low six bits of byte 2 are spare.
        let bytes = [0, 0, 0, 0, TAG_BITFIELD, 0, 0, 0, 10, 0xC0, 0x01];
        let err = Envelope::decode(&bytes).unwrap_err();
        assert_eq!(err, DecodeError::BadBitfield(BitfieldError::SpareBitsSet));
    }

    // ---- validation ----

    #[test]
    fn accepts_in_policy_messages() {
        assert!(
            policy()
                .validate(&env(OverlayMessage::Have { piece: 2 }))
                .is_ok()
        );
        assert!(
            policy()
                .validate(&env(OverlayMessage::Request {
                    piece: 0,
                    offset: 0,
                    length: 8,
                }))
                .is_ok()
        );
        // Final piece is 5 bytes; a 5-byte block starting at 0 fits.
        assert!(
            policy()
                .validate(&env(OverlayMessage::Request {
                    piece: 2,
                    offset: 0,
                    length: 5,
                }))
                .is_ok()
        );
    }

    #[test]
    fn rejects_wrong_job() {
        let mut envelope = env(OverlayMessage::Have { piece: 0 });
        envelope.job_id = "other".to_string();
        assert_eq!(
            policy().validate(&envelope),
            Err(ProtocolError::JobMismatch)
        );
    }

    #[test]
    fn rejects_piece_out_of_range() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Have { piece: 3 })),
            Err(ProtocolError::PieceOutOfRange { piece: 3 })
        );
    }

    #[test]
    fn rejects_empty_want() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Want { pieces: vec![] })),
            Err(ProtocolError::EmptyWant)
        );
    }

    #[test]
    fn rejects_want_with_bad_piece() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Want { pieces: vec![0, 3] })),
            Err(ProtocolError::PieceOutOfRange { piece: 3 })
        );
    }

    #[test]
    fn rejects_oversized_request() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Request {
                piece: 0,
                offset: 0,
                length: 9,
            })),
            Err(ProtocolError::BlockTooLarge { length: 9, max: 8 })
        );
    }

    #[test]
    fn rejects_request_past_piece_end() {
        // length 8 <= max, but offset 8 + 8 = 16 > piece 0's size of 10.
        assert_eq!(
            policy().validate(&env(OverlayMessage::Request {
                piece: 0,
                offset: 8,
                length: 8,
            })),
            Err(ProtocolError::BlockOutOfBounds {
                piece: 0,
                offset: 8,
                length: 8,
            })
        );
    }

    #[test]
    fn rejects_zero_length_request() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Request {
                piece: 0,
                offset: 0,
                length: 0,
            })),
            Err(ProtocolError::BlockOutOfBounds {
                piece: 0,
                offset: 0,
                length: 0,
            })
        );
    }

    #[test]
    fn rejects_cancel_past_piece_end() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Cancel {
                piece: 2,
                offset: 4,
                length: 2,
            })),
            Err(ProtocolError::BlockOutOfBounds {
                piece: 2,
                offset: 4,
                length: 2,
            })
        );
    }

    #[test]
    fn rejects_oversized_block_payload() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Block {
                piece: 0,
                offset: 0,
                data: vec![0u8; 9],
            })),
            Err(ProtocolError::BlockTooLarge { length: 9, max: 8 })
        );
    }

    #[test]
    fn rejects_bitfield_of_wrong_length() {
        let bf = Bitfield::with_len(4); // torrent has 3 pieces
        assert_eq!(
            policy().validate(&env(OverlayMessage::Bitfield(bf))),
            Err(ProtocolError::BitfieldLengthMismatch {
                expected: 3,
                got: 4,
            })
        );
    }

    #[test]
    fn rejects_error_with_empty_code() {
        assert_eq!(
            policy().validate(&env(OverlayMessage::Error {
                code: String::new(),
                message: "x".to_string(),
            })),
            Err(ProtocolError::EmptyErrorCode)
        );
    }
}
