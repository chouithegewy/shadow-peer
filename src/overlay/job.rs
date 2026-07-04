//! Job lifecycle state machine (SDD §5, SRD-FR-003).
//!
//! A job moves `created → queued → acquiring_metadata → downloading → ready`, and may
//! divert to a terminal state: `canceled` (before it is ready), `failed` (only while a
//! worker is actively acquiring), or `expired` (TTL cleanup, from any live state past
//! `created`). Encoding the legal transitions in one place lets the coordinator reject
//! impossible moves instead of silently corrupting job state. This is transport- and
//! storage-agnostic; the bridge's existing four-state manager is a subset of this.

/// A job's lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Created,
    Queued,
    AcquiringMetadata,
    Downloading,
    Ready,
    Failed,
    Canceled,
    Expired,
}

/// A rejected state transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidTransition {
    pub from: JobState,
    pub to: JobState,
}

impl JobState {
    /// Stable snake_case wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Created => "created",
            JobState::Queued => "queued",
            JobState::AcquiringMetadata => "acquiring_metadata",
            JobState::Downloading => "downloading",
            JobState::Ready => "ready",
            JobState::Failed => "failed",
            JobState::Canceled => "canceled",
            JobState::Expired => "expired",
        }
    }

    /// Whether this is an end state with no outgoing transitions.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Failed | JobState::Canceled | JobState::Expired
        )
    }

    /// Whether moving directly from `self` to `next` is allowed.
    pub fn can_transition_to(self, next: JobState) -> bool {
        use JobState::*;
        matches!(
            (self, next),
            (Created, Queued)
                | (Queued, AcquiringMetadata)
                | (AcquiringMetadata, Downloading)
                | (Downloading, Ready)
                | (Created | Queued | AcquiringMetadata | Downloading, Canceled)
                | (Queued | AcquiringMetadata | Downloading | Ready, Expired)
                | (AcquiringMetadata | Downloading, Failed)
        )
    }

    /// Move to `next`, updating `self` on success and leaving it unchanged on rejection.
    pub fn transition(&mut self, next: JobState) -> Result<(), InvalidTransition> {
        if self.can_transition_to(next) {
            *self = next;
            Ok(())
        } else {
            Err(InvalidTransition {
                from: *self,
                to: next,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::JobState::*;
    use super::*;

    #[test]
    fn happy_path_runs_to_ready() {
        let mut state = Created;
        for next in [Queued, AcquiringMetadata, Downloading, Ready] {
            state.transition(next).unwrap();
        }
        assert_eq!(state, Ready);
    }

    #[test]
    fn terminal_states_are_terminal() {
        for state in [Failed, Canceled, Expired] {
            assert!(state.is_terminal());
        }
        for state in [Created, Queued, AcquiringMetadata, Downloading, Ready] {
            assert!(!state.is_terminal());
        }
    }

    #[test]
    fn cannot_skip_states() {
        assert!(!Created.can_transition_to(Downloading));
        assert!(!Queued.can_transition_to(Ready));
    }

    #[test]
    fn cannot_leave_a_terminal_state() {
        let mut state = Canceled;
        assert_eq!(
            state.transition(Queued),
            Err(InvalidTransition {
                from: Canceled,
                to: Queued
            })
        );
        assert_eq!(state, Canceled); // unchanged
    }

    #[test]
    fn cancel_allowed_before_ready_only() {
        assert!(Downloading.can_transition_to(Canceled));
        assert!(Created.can_transition_to(Canceled));
        assert!(!Ready.can_transition_to(Canceled)); // ready jobs expire, not cancel
    }

    #[test]
    fn expire_allowed_from_live_states_past_created() {
        assert!(Ready.can_transition_to(Expired));
        assert!(Downloading.can_transition_to(Expired));
        assert!(!Created.can_transition_to(Expired));
    }

    #[test]
    fn fail_allowed_only_while_acquiring() {
        assert!(AcquiringMetadata.can_transition_to(Failed));
        assert!(Downloading.can_transition_to(Failed));
        assert!(!Queued.can_transition_to(Failed));
        assert!(!Ready.can_transition_to(Failed));
    }

    #[test]
    fn as_str_is_snake_case() {
        assert_eq!(Created.as_str(), "created");
        assert_eq!(AcquiringMetadata.as_str(), "acquiring_metadata");
        assert_eq!(Ready.as_str(), "ready");
        assert_eq!(Expired.as_str(), "expired");
    }
}
