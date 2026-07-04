//! Sender scoring and banning (SRD-FR-022, SDD §8).
//!
//! Peers that deliver invalid pieces or violate the protocol lose score and are banned
//! once they cross a threshold, so a misbehaving peer is dropped instead of trusted
//! indefinitely. Time is passed in as a millisecond timestamp (`now`) rather than read
//! from a clock, keeping the logic pure and deterministically testable.

use std::collections::HashMap;

/// Tunable scoring policy.
#[derive(Clone, Debug)]
pub struct ScoreConfig {
    /// Starting score for a newly seen peer.
    pub initial: i32,
    /// Upper bound so a generous peer cannot bank unlimited credit.
    pub max_score: i32,
    /// Added per verified piece.
    pub valid_reward: i32,
    /// Added (negative) per invalid piece.
    pub invalid_penalty: i32,
    /// Added (negative) per protocol violation.
    pub violation_penalty: i32,
    /// A score at or below this bans the peer.
    pub ban_threshold: i32,
    /// How long a ban lasts, in milliseconds.
    pub ban_millis: u64,
}

impl Default for ScoreConfig {
    fn default() -> Self {
        Self {
            initial: 100,
            max_score: 100,
            valid_reward: 1,
            invalid_penalty: -50,
            violation_penalty: -20,
            ban_threshold: 0,
            ban_millis: 10 * 60 * 1000,
        }
    }
}

/// Something a peer did that affects its score.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Delivered a block/piece that verified against trusted metadata.
    ValidPiece,
    /// Delivered data that failed hash verification.
    InvalidPiece,
    /// Sent a message rejected by protocol validation.
    Violation,
}

#[derive(Clone, Debug)]
struct PeerRecord {
    score: i32,
    banned_until: Option<u64>,
}

/// Tracks per-peer scores and bans.
pub struct Scoreboard {
    config: ScoreConfig,
    peers: HashMap<String, PeerRecord>,
}

impl Scoreboard {
    /// A scoreboard with the given policy.
    pub fn new(config: ScoreConfig) -> Self {
        Self {
            config,
            peers: HashMap::new(),
        }
    }

    /// A scoreboard with the default policy.
    pub fn with_defaults() -> Self {
        Self::new(ScoreConfig::default())
    }

    /// Current score for `peer` (the configured initial value if never seen).
    pub fn score(&self, peer: &str) -> i32 {
        self.peers
            .get(peer)
            .map_or(self.config.initial, |record| record.score)
    }

    /// Whether `peer` is banned at time `now`.
    pub fn is_banned(&self, peer: &str, now: u64) -> bool {
        self.peers
            .get(peer)
            .and_then(|record| record.banned_until)
            .is_some_and(|until| now < until)
    }

    /// Apply `event` for `peer` at time `now`; returns whether the peer is now banned.
    pub fn record(&mut self, peer: &str, event: Event, now: u64) -> bool {
        let delta = match event {
            Event::ValidPiece => self.config.valid_reward,
            Event::InvalidPiece => self.config.invalid_penalty,
            Event::Violation => self.config.violation_penalty,
        };
        let initial = self.config.initial;
        let max_score = self.config.max_score;
        let ban_threshold = self.config.ban_threshold;
        let ban_millis = self.config.ban_millis;

        let record = self.peers.entry(peer.to_string()).or_insert(PeerRecord {
            score: initial,
            banned_until: None,
        });
        record.score = record.score.saturating_add(delta).min(max_score);
        if record.score <= ban_threshold {
            record.banned_until = Some(now.saturating_add(ban_millis));
        }
        record.banned_until.is_some_and(|until| now < until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_peer_starts_at_initial_and_unbanned() {
        let board = Scoreboard::with_defaults();
        assert_eq!(board.score("peerA"), 100);
        assert!(!board.is_banned("peerA", 0));
    }

    #[test]
    fn valid_pieces_raise_score_but_cap_at_max() {
        let mut board = Scoreboard::with_defaults();
        for _ in 0..5 {
            board.record("peerA", Event::ValidPiece, 0);
        }
        assert_eq!(board.score("peerA"), 100); // capped at max_score
    }

    #[test]
    fn valid_pieces_recover_score_after_penalty() {
        let mut board = Scoreboard::with_defaults();
        board.record("peerA", Event::InvalidPiece, 0); // 100 -> 50
        assert_eq!(board.score("peerA"), 50);
        for _ in 0..3 {
            board.record("peerA", Event::ValidPiece, 0); // 50 -> 53
        }
        assert_eq!(board.score("peerA"), 53);
    }

    #[test]
    fn single_invalid_piece_does_not_ban() {
        let mut board = Scoreboard::with_defaults();
        let banned = board.record("peerA", Event::InvalidPiece, 0);
        assert!(!banned);
        assert!(!board.is_banned("peerA", 0));
    }

    #[test]
    fn repeated_invalid_pieces_ban_the_peer() {
        let mut board = Scoreboard::with_defaults();
        board.record("peerA", Event::InvalidPiece, 1_000); // 100 -> 50
        let banned = board.record("peerA", Event::InvalidPiece, 1_000); // 50 -> 0, <= threshold
        assert!(banned);
        assert!(board.is_banned("peerA", 1_000));
    }

    #[test]
    fn ban_expires_after_ban_duration() {
        let mut board = Scoreboard::with_defaults();
        board.record("peerA", Event::InvalidPiece, 1_000);
        board.record("peerA", Event::InvalidPiece, 1_000); // banned at t=1000 for 600_000ms
        assert!(board.is_banned("peerA", 1_000 + 599_999));
        assert!(!board.is_banned("peerA", 1_000 + 600_000));
    }

    #[test]
    fn violations_penalize_score() {
        let mut board = Scoreboard::with_defaults();
        board.record("peerA", Event::Violation, 0); // 100 -> 80
        assert_eq!(board.score("peerA"), 80);
    }
}
