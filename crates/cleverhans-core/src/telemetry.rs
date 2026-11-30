//! The stable telemetry event contract (`cleverhans::telemetry::*`).
//!
//! The framework crates carry no metrics dependency: they emit structured
//! `tracing` events under these targets, and any subscriber converts them —
//! the service's OTEL layer, or an in-process host's own. Target names and
//! field names are part of the contract; adding a field is
//! backwards-compatible, renaming one is not.
//!
//! | target | fields |
//! |---|---|
//! | `cleverhans::telemetry::proposal` | `action_id`, `state`, `reason` |
//! | `cleverhans::telemetry::session` | `phase` (`opened`/`closed`), `reason`, `duration_ms` |
//! | `cleverhans::telemetry::delivery` | `endpoint`, `outcome`, `status`, `duration_ms` |
//! | `cleverhans::telemetry::delivery_retry` | `action_id`, `attempt` |
//! | `cleverhans::telemetry::llm` | `outcome`, `duration_ms` |
//! | `cleverhans::telemetry::view` | `view_id`, `outcome` |
//! | `cleverhans::telemetry::suggestion` | `suggestion_id`, `status` |
//!
//! A `view` event is one registered view a turn named (spec §4.4); its
//! `outcome` is one of [`ViewOutcome`]'s labels. A view ID the client named
//! that is not registered emits nothing, so client strings never become
//! label values. A `suggestion` event closes one `RequestSuggestion`
//! (spec §6.3); `suggestion_id` is empty when the request named no
//! registered suggestion point, for the same reason.
//!
//! Events are emitted at `INFO`. A subscriber that turns them into metrics
//! must not sit behind a log-level filter, or the counters go silently
//! empty when an operator turns logging down.

use std::fmt::Display;
use std::time::Instant;

/// Records one proposal lifecycle transition (spec §7).
///
/// Call this *after* the store transition succeeded: the signal mirrors the
/// state machine, not attempted edges, so a rejected transition never shows
/// up as a state change that did not happen.
pub fn proposal_state(action_id: &str, state: impl Display, reason: Option<&str>) {
    tracing::info!(
        target: "cleverhans::telemetry::proposal",
        action_id,
        state = %state,
        reason = reason.unwrap_or(""),
        "proposal state"
    );
}

/// What became of one view a turn named (spec §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewOutcome {
    /// Read and shown to the model.
    Shown,
    /// A required param could not be filled from context, or a filled
    /// value failed its type; not read.
    UnresolvedParam,
    /// The authz seam denied the read.
    Denied,
    /// The mandate seam denied the read.
    OutOfMandate,
    /// The reader returned an error.
    ReaderFailed,
    /// The data exceeded the size bound; not shown, never truncated.
    TooLarge,
    /// The turn had already read its maximum number of views; not read.
    OverLimit,
}

impl ViewOutcome {
    /// The stable `outcome` label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Shown => "shown",
            Self::UnresolvedParam => "unresolved_param",
            Self::Denied => "denied",
            Self::OutOfMandate => "out_of_mandate",
            Self::ReaderFailed => "reader_failed",
            Self::TooLarge => "too_large",
            Self::OverLimit => "over_limit",
        }
    }
}

/// Records what became of one registered view a turn named (spec §4.4).
pub fn view_read(view_id: &str, outcome: ViewOutcome) {
    tracing::info!(
        target: "cleverhans::telemetry::view",
        view_id,
        outcome = outcome.label(),
        "view read"
    );
}

/// Records the `SuggestionResult` that closed one suggestion request
/// (spec §6.3). Pass an empty `suggestion_id` for a point that is not
/// registered.
pub fn suggestion_result(suggestion_id: &str, status: impl Display) {
    tracing::info!(
        target: "cleverhans::telemetry::suggestion",
        suggestion_id,
        status = %status,
        "suggestion result"
    );
}

/// The open/closed pair for one envelope session, as an RAII guard.
///
/// `closed` is emitted on drop rather than at each exit, so a task abort,
/// a panic, or a `return` added later cannot leak the paired
/// `cleverhans.sessions.active` increment — an up-down counter that only
/// ever drifts upward never recovers without a restart.
pub struct SessionSpan {
    started: Instant,
    reason: &'static str,
}

impl SessionSpan {
    /// Emits `phase = "opened"` and starts the duration clock.
    #[must_use]
    pub fn open() -> Self {
        tracing::info!(
            target: "cleverhans::telemetry::session",
            phase = "opened",
            "envelope session opened"
        );
        Self {
            started: Instant::now(),
            reason: "closed",
        }
    }

    /// Overrides the `reason` reported when the session closes.
    pub fn set_reason(&mut self, reason: &'static str) {
        self.reason = reason;
    }
}

impl Drop for SessionSpan {
    fn drop(&mut self) {
        tracing::info!(
            target: "cleverhans::telemetry::session",
            phase = "closed",
            reason = self.reason,
            duration_ms = self.started.elapsed().as_millis() as u64,
            "envelope session closed"
        );
    }
}
