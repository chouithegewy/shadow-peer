use crate::overlay::base64;
use crate::overlay::hmac::hmac_sha1;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Errors that can occur during token verification
#[derive(Debug, PartialEq)]
pub(crate) enum AuthError {
    Malformed,
    Expired,
    BadSignature,
}

/// Mints a new authentication token with the given secret and time-to-live.
pub(crate) fn mint_token(secret: &str, ttl: Duration) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("SystemTime before UNIX_EPOCH");
    let expires = now + ttl;
    let expires_str = expires.as_secs().to_string();

    let signature = hmac_sha1(secret.as_bytes(), expires_str.as_bytes());
    let signature_b64 = base64::encode(&signature);

    format!("{}:{}", expires_str, signature_b64)
}

/// Verifies a token against the provided secret.
pub(crate) fn verify_token(secret: &str, token: &str) -> Result<(), AuthError> {
    let parts: Vec<&str> = token.splitn(2, ':').collect();
    if parts.len() != 2 {
        return Err(AuthError::Malformed);
    }

    let expires_str = parts[0];
    let provided_sig = parts[1];

    let expires_secs: u64 = expires_str.parse().map_err(|_| AuthError::Malformed)?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("SystemTime before UNIX_EPOCH")
        .as_secs();

    if now > expires_secs {
        return Err(AuthError::Expired);
    }

    let expected_sig = hmac_sha1(secret.as_bytes(), expires_str.as_bytes());
    let expected_sig_b64 = base64::encode(&expected_sig);

    if constant_time_eq(provided_sig.as_bytes(), expected_sig_b64.as_bytes()) {
        Ok(())
    } else {
        Err(AuthError::BadSignature)
    }
}

/// Compares two byte slices in constant time.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut result = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        result |= x ^ y;
    }
    result == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_and_verify_roundtrip() {
        let token = mint_token("test-secret", Duration::from_secs(600));
        assert_eq!(verify_token("test-secret", &token), Ok(()));
    }

    #[test]
    fn expired_token_is_rejected() {
        let token = mint_token("test-secret", Duration::from_secs(0));
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(verify_token("test-secret", &token), Err(AuthError::Expired));
    }

    #[test]
    fn wrong_secret_is_rejected() {
        let token = mint_token("secret-a", Duration::from_secs(600));
        assert_eq!(
            verify_token("secret-b", &token),
            Err(AuthError::BadSignature)
        );
    }

    #[test]
    fn tampered_token_is_rejected() {
        let mut token = mint_token("test-secret", Duration::from_secs(600));
        token.push('a');
        assert_eq!(
            verify_token("test-secret", &token),
            Err(AuthError::BadSignature)
        );
    }

    #[test]
    fn malformed_token_is_rejected() {
        assert_eq!(
            verify_token("test-secret", "no-colon-here"),
            Err(AuthError::Malformed)
        );
        assert_eq!(
            verify_token("test-secret", "notanumber:abc"),
            Err(AuthError::Malformed)
        );
    }

    #[test]
    fn constant_time_eq_matches_plain_equality() {
        assert!(constant_time_eq(b"hello", b"hello"));
        assert!(!constant_time_eq(b"hello", b"world"));
        assert!(!constant_time_eq(b"hello", b"hell"));
    }
}
