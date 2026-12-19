//! Port of `crates/desktop/ui/src/lib/composer-state.ts`.
//!
//! Pure state machine for the composer's phases and what its two send-shaped
//! gestures (`press` = Enter / Send or Steer tap, `interrupt` = Cmd/Ctrl+Enter
//! or hold-and-release) do in each phase.

/// Idle; a turn running with nothing queued; a turn running with steers queued behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ComposerPhase {
    #[default]
    Idle,
    Running,
    Queued,
}

/// Action emitted by a send-shaped gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SendAction {
    /// Start a new turn (idle session or new chat).
    Send,
    /// Queue a steer into the running turn.
    Steer,
    /// Cancel the running turn and send the box's text immediately.
    Interject,
    /// Box is empty while steers are queued: cancel the turn and deliver the queued steers now.
    Flush,
}

/// Derive the composer phase from whether a turn is running and how many non-held steers are queued.
#[inline]
pub const fn phase(running: bool, queued_steers: usize) -> ComposerPhase {
    if !running {
        ComposerPhase::Idle
    } else if queued_steers > 0 {
        ComposerPhase::Queued
    } else {
        ComposerPhase::Running
    }
}

/// Plain Enter / Send tap: starts a turn when idle, queues a steer when running, or `None` if empty.
#[inline]
pub const fn press(p: ComposerPhase, filled: bool) -> Option<SendAction> {
    if !filled {
        return None;
    }
    match p {
        ComposerPhase::Idle => Some(SendAction::Send),
        ComposerPhase::Running | ComposerPhase::Queued => Some(SendAction::Steer),
    }
}

/// Cmd/Ctrl+Enter or hold-release on the send button:
/// - Idle + filled -> `Send`
/// - Running/Queued + filled -> `Interject`
/// - Queued + empty -> `Flush`
/// - Otherwise -> `None`
#[inline]
pub const fn interrupt(p: ComposerPhase, filled: bool) -> Option<SendAction> {
    match p {
        ComposerPhase::Idle => {
            if filled {
                Some(SendAction::Send)
            } else {
                None
            }
        }
        ComposerPhase::Running => {
            if filled {
                Some(SendAction::Interject)
            } else {
                None
            }
        }
        ComposerPhase::Queued => {
            if filled {
                Some(SendAction::Interject)
            } else {
                Some(SendAction::Flush)
            }
        }
    }
}
