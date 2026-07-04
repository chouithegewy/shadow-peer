//! HMAC-SHA1 (RFC 2104) over the crate's own SHA-1.
//!
//! Used to mint short-lived TURN credentials (see [`super::turn`]); the coturn REST-API
//! credential scheme is HMAC-SHA1 of a username string keyed by a shared secret. Kept
//! dependency-free by layering on [`super::sha1`].

use super::sha1::sha1;

const BLOCK: usize = 64;

/// HMAC-SHA1 of `message` under `key`.
pub fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    // Keys longer than the block size are replaced by their hash (RFC 2104).
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        key_block[..20].copy_from_slice(&sha1(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for ((ipad_byte, opad_byte), key_byte) in
        ipad.iter_mut().zip(opad.iter_mut()).zip(key_block.iter())
    {
        *ipad_byte ^= *key_byte;
        *opad_byte ^= *key_byte;
    }

    let mut inner = Vec::with_capacity(BLOCK + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha1(&inner);

    let mut outer = Vec::with_capacity(BLOCK + inner_hash.len());
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn rfc2202_case1_short_key() {
        // key = 0x0b x20, data = "Hi There"
        let key = [0x0bu8; 20];
        assert_eq!(
            hex(&hmac_sha1(&key, b"Hi There")),
            "b617318655057264e28bc0b6fb378c8ef146be00"
        );
    }

    #[test]
    fn wikipedia_vector() {
        assert_eq!(
            hex(&hmac_sha1(
                b"key",
                b"The quick brown fox jumps over the lazy dog"
            )),
            "de7c9b85b8b78aa6bc8a7a36f70a90701c9db4d9"
        );
    }

    #[test]
    fn rfc2202_case7_key_longer_than_block() {
        // key = 0xaa x80 (> 64-byte block) exercises the key-is-hashed path.
        let key = [0xaau8; 80];
        let data = b"Test Using Larger Than Block-Size Key and Larger Than One Block-Size Data";
        assert_eq!(
            hex(&hmac_sha1(&key, data)),
            "e8e99d0f45237d786d6bbaa7965c7808bbff1a91"
        );
    }
}
