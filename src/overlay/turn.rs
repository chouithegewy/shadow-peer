//! Short-lived TURN credentials (SRD-FR-019, SDD §4.4).
//!
//! Implements the widely-deployed coturn "REST API" / `use-auth-secret` scheme
//! (draft-uberti-behave-turn-rest): a coordinator and TURN server share a secret, and
//! the coordinator mints ephemeral credentials the browser presents to the relay:
//!
//! ```text
//! username = "<unix-expiry>:<session>"
//! password = base64( HMAC-SHA1( username, shared_secret ) )
//! ```
//!
//! The TURN server recomputes the password from the username and its own copy of the
//! secret and rejects it once the embedded expiry passes — so credentials are scoped and
//! self-expiring, and the coordinator never has to push per-session state to the relay.
//! Time is passed in (`now`, unix seconds) to keep minting and verification deterministic.

use super::base64;
use super::hmac::hmac_sha1;

/// A minted TURN credential ready to hand to a browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnCredential {
    pub username: String,
    pub password: String,
    pub expires_at: u64,
}

/// Why a presented credential is rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnError {
    /// The username was not `"<unix-seconds>:<session>"`.
    Malformed,
    /// The embedded expiry has passed.
    Expired,
    /// The password did not match the recomputed HMAC.
    BadSignature,
}

/// Mint a credential for `session`, valid for `ttl_seconds` from `now`.
pub fn mint(secret: &[u8], session: &str, now: u64, ttl_seconds: u64) -> TurnCredential {
    let expires_at = now.saturating_add(ttl_seconds);
    let username = format!("{expires_at}:{session}");
    let password = base64::encode(&hmac_sha1(secret, username.as_bytes()));
    TurnCredential {
        username,
        password,
        expires_at,
    }
}

/// Verify a presented `username`/`password` against the shared `secret` at time `now`.
pub fn verify(secret: &[u8], username: &str, password: &str, now: u64) -> Result<(), TurnError> {
    let (expiry, _session) = username.split_once(':').ok_or(TurnError::Malformed)?;
    let expires_at: u64 = expiry.parse().map_err(|_| TurnError::Malformed)?;
    if now >= expires_at {
        return Err(TurnError::Expired);
    }

    let expected = base64::encode(&hmac_sha1(secret, username.as_bytes()));
    if constant_time_eq(expected.as_bytes(), password.as_bytes()) {
        Ok(())
    } else {
        Err(TurnError::BadSignature)
    }
}

/// Compare two byte slices without leaking a match position through timing.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"shared-turn-secret";

    #[test]
    fn username_encodes_expiry_and_session() {
        let cred = mint(SECRET, "job42-peerA", 1_000, 600);
        assert_eq!(cred.expires_at, 1_600);
        assert_eq!(cred.username, "1600:job42-peerA");
        assert!(!cred.password.is_empty());
    }

    #[test]
    fn minted_credential_verifies_before_expiry() {
        let cred = mint(SECRET, "sess", 1_000, 600);
        assert_eq!(
            verify(SECRET, &cred.username, &cred.password, 1_599),
            Ok(())
        );
    }

    #[test]
    fn credential_is_rejected_at_and_after_expiry() {
        let cred = mint(SECRET, "sess", 1_000, 600); // expires_at = 1600
        assert_eq!(
            verify(SECRET, &cred.username, &cred.password, 1_600),
            Err(TurnError::Expired)
        );
        assert_eq!(
            verify(SECRET, &cred.username, &cred.password, 2_000),
            Err(TurnError::Expired)
        );
    }

    #[test]
    fn wrong_secret_is_rejected() {
        let cred = mint(SECRET, "sess", 1_000, 600);
        assert_eq!(
            verify(b"other-secret", &cred.username, &cred.password, 1_100),
            Err(TurnError::BadSignature)
        );
    }

    #[test]
    fn tampered_username_is_rejected() {
        let cred = mint(SECRET, "sess", 1_000, 600);
        // Attacker keeps the password but extends the expiry in the username.
        let forged = "9999999999:sess";
        assert_eq!(
            verify(SECRET, forged, &cred.password, 1_100),
            Err(TurnError::BadSignature)
        );
    }

    #[test]
    fn malformed_username_is_rejected() {
        assert_eq!(
            verify(SECRET, "no-colon", "pw", 1_100),
            Err(TurnError::Malformed)
        );
        assert_eq!(
            verify(SECRET, "notanumber:sess", "pw", 1_100),
            Err(TurnError::Malformed)
        );
    }

    #[test]
    fn constant_time_eq_matches_plain_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
