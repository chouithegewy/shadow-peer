//! Standard base64 (RFC 4648) encode/decode, dependency-free.
//!
//! TURN credential passwords are `base64(HMAC-SHA1(...))`; keeping a tiny correct codec
//! here avoids a dependency the offline build cannot fetch. Uses the standard alphabet
//! with `=` padding.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Why decoding failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Base64Error {
    /// Input length was not a multiple of 4.
    InvalidLength,
    /// A non-alphabet byte appeared.
    InvalidChar(u8),
    /// `=` padding appeared anywhere but the end of the final quad.
    InvalidPadding,
}

/// Encode bytes to a base64 string.
pub fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Decode a base64 string back to bytes.
pub fn decode(input: &str) -> Result<Vec<u8>, Base64Error> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength);
    }

    let chunk_count = bytes.len() / 4;
    let mut out = Vec::with_capacity(chunk_count * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let is_last = index + 1 == chunk_count;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        // Padding is only ever the last one or two symbols of the final quad.
        if (pad2 || pad3) && !is_last {
            return Err(Base64Error::InvalidPadding);
        }
        if pad2 && !pad3 {
            return Err(Base64Error::InvalidPadding);
        }

        let s0 = symbol(chunk[0])?;
        let s1 = symbol(chunk[1])?;
        let s2 = if pad2 { 0 } else { symbol(chunk[2])? };
        let s3 = if pad3 { 0 } else { symbol(chunk[3])? };

        out.push((s0 << 2) | (s1 >> 4));
        if !pad2 {
            out.push(((s1 & 0x0f) << 4) | (s2 >> 2));
        }
        if !pad3 {
            out.push(((s2 & 0x03) << 6) | s3);
        }
    }
    Ok(out)
}

fn symbol(byte: u8) -> Result<u8, Base64Error> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        other => Err(Base64Error::InvalidChar(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 4648 §10 test vectors.
    const VECTORS: &[(&[u8], &str)] = &[
        (b"", ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
    ];

    #[test]
    fn encodes_rfc4648_vectors() {
        for (raw, encoded) in VECTORS {
            assert_eq!(encode(raw), *encoded, "encoding {raw:?}");
        }
    }

    #[test]
    fn decodes_rfc4648_vectors() {
        for (raw, encoded) in VECTORS {
            assert_eq!(decode(encoded), Ok(raw.to_vec()), "decoding {encoded}");
        }
    }

    #[test]
    fn roundtrips_binary() {
        let data: Vec<u8> = (0u16..=255).map(|b| b as u8).collect();
        assert_eq!(decode(&encode(&data)), Ok(data));
    }

    #[test]
    fn decode_rejects_bad_length() {
        assert_eq!(decode("Zm9"), Err(Base64Error::InvalidLength));
    }

    #[test]
    fn decode_rejects_invalid_char() {
        assert_eq!(decode("Z@=="), Err(Base64Error::InvalidChar(b'@')));
    }

    #[test]
    fn decode_rejects_padding_in_middle() {
        assert_eq!(decode("Zg==Zg=="), Err(Base64Error::InvalidPadding));
    }
}
