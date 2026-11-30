//! Timeouts for an HTTP [`crate::seams::LlmProvider`].
//!
//! A model server that hangs must not keep a turn open forever. A provider
//! applies three timeouts to every completion:
//!
//! - **connect** — the TCP and TLS connection to the server;
//! - **deadline** — the whole completion, from the request until the answer
//!   (or the stream) ends;
//! - **idle** — the longest wait for the next piece of a streamed answer
//!   once the response has started, so a server that stops sending is
//!   noticed before the deadline.
//!
//! The HTTP client applies the connect timeout; [`CompletionClock`] applies
//! the other two. A timeout that fires is an [`LlmError::Timeout`], which the
//! agent handles like any other provider error.

use std::future::Future;
use std::time::Duration;

use futures_core::Stream;
use futures_util::StreamExt;
use tokio::time::Instant;

use crate::error::{LlmError, LlmTimeout};

/// Default [`LlmTimeouts::connect`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default [`LlmTimeouts::deadline`].
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(60);
/// Default [`LlmTimeouts::idle`].
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The timeouts a provider applies to one completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmTimeouts {
    /// Connecting to the server. Default 10 s.
    pub connect: Duration,
    /// The whole completion, from the request until the answer ends.
    /// Default 60 s.
    pub deadline: Duration,
    /// The longest wait for the next piece of a streamed answer. Default
    /// 30 s.
    pub idle: Duration,
}

impl Default for LlmTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            deadline: DEFAULT_DEADLINE,
            idle: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

impl LlmTimeouts {
    /// Starts the deadline of one completion. Call it before the request is
    /// sent.
    #[must_use]
    pub fn start(&self) -> CompletionClock {
        CompletionClock {
            deadline_at: later(Instant::now(), self.deadline),
            timeouts: *self,
        }
    }

    /// The error for a connect timeout.
    #[must_use]
    pub fn connect_error(&self) -> LlmError {
        LlmError::Timeout {
            kind: LlmTimeout::Connect,
            after: self.connect,
        }
    }
}

/// The deadline and idle clock of one completion, from
/// [`LlmTimeouts::start`].
#[derive(Debug, Clone, Copy)]
pub struct CompletionClock {
    deadline_at: Instant,
    timeouts: LlmTimeouts,
}

impl CompletionClock {
    /// Awaits `future` (sending the request, reading a whole body) under the
    /// deadline.
    ///
    /// # Errors
    ///
    /// [`LlmError::Timeout`] with [`LlmTimeout::Deadline`] when the deadline
    /// passes first.
    pub async fn within<F: Future>(&self, future: F) -> Result<F::Output, LlmError> {
        tokio::time::timeout_at(self.deadline_at, future)
            .await
            .map_err(|_| self.error(LlmTimeout::Deadline))
    }

    /// Awaits the next item of a streamed answer under the idle timeout and
    /// the deadline, whichever ends first.
    ///
    /// # Errors
    ///
    /// [`LlmError::Timeout`] naming the timeout that fired.
    pub async fn next<S: Stream + Unpin>(
        &self,
        stream: &mut S,
    ) -> Result<Option<S::Item>, LlmError> {
        let idle_at = later(Instant::now(), self.timeouts.idle);
        let (at, kind) = if idle_at < self.deadline_at {
            (idle_at, LlmTimeout::Idle)
        } else {
            (self.deadline_at, LlmTimeout::Deadline)
        };
        tokio::time::timeout_at(at, stream.next())
            .await
            .map_err(|_| self.error(kind))
    }

    fn error(&self, kind: LlmTimeout) -> LlmError {
        let after = match kind {
            LlmTimeout::Connect => self.timeouts.connect,
            LlmTimeout::Deadline => self.timeouts.deadline,
            LlmTimeout::Idle => self.timeouts.idle,
        };
        LlmError::Timeout { kind, after }
    }
}

/// `start + duration`, or about thirty years from `start` when that
/// overflows.
fn later(start: Instant, duration: Duration) -> Instant {
    start
        .checked_add(duration)
        .unwrap_or_else(|| start + Duration::from_secs(86_400 * 365 * 30))
}

#[cfg(test)]
mod tests {
    use futures_util::stream;

    use super::*;

    fn timeouts(deadline_ms: u64, idle_ms: u64) -> LlmTimeouts {
        LlmTimeouts {
            connect: Duration::from_secs(1),
            deadline: Duration::from_millis(deadline_ms),
            idle: Duration::from_millis(idle_ms),
        }
    }

    #[test]
    fn defaults_are_ten_sixty_and_thirty_seconds() {
        let timeouts = LlmTimeouts::default();

        assert_eq!(timeouts.connect, Duration::from_secs(10));
        assert_eq!(timeouts.deadline, Duration::from_secs(60));
        assert_eq!(timeouts.idle, Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_stops_sending_hits_the_idle_timeout() {
        let clock = timeouts(1000, 100).start();
        let mut items = stream::iter([1]).chain(stream::pending());

        assert_eq!(clock.next(&mut items).await.expect("first item"), Some(1));
        let err = clock.next(&mut items).await.expect_err("idle");

        assert!(
            matches!(err, LlmError::Timeout { kind: LlmTimeout::Idle, after }
                if after == Duration::from_millis(100)),
            "got {err:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_keeps_sending_hits_the_deadline() {
        let clock = timeouts(250, 100).start();
        let mut items = Box::pin(stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Some(((), ()))
        }));

        let err = loop {
            if let Err(err) = clock.next(&mut items).await {
                break err;
            }
        };

        assert!(
            matches!(err, LlmError::Timeout { kind: LlmTimeout::Deadline, after }
                if after == Duration::from_millis(250)),
            "got {err:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn within_stops_a_future_at_the_deadline() {
        let clock = timeouts(200, 100).start();

        let err = clock
            .within(std::future::pending::<()>())
            .await
            .expect_err("deadline");

        assert!(matches!(
            err,
            LlmError::Timeout {
                kind: LlmTimeout::Deadline,
                ..
            }
        ));
    }

    #[test]
    fn the_message_names_the_timeout_and_its_duration() {
        let idle = LlmError::Timeout {
            kind: LlmTimeout::Idle,
            after: Duration::from_secs(30),
        };
        let deadline = LlmError::Timeout {
            kind: LlmTimeout::Deadline,
            after: Duration::from_secs(60),
        };
        let connect = LlmTimeouts::default().connect_error();

        assert_eq!(
            idle.to_string(),
            "llm provider timeout: the stream sent nothing for 30s (idle timeout)"
        );
        assert_eq!(
            deadline.to_string(),
            "llm provider timeout: the completion did not end within 60s (deadline)"
        );
        assert_eq!(
            connect.to_string(),
            "llm provider timeout: no connection after 10s (connect timeout)"
        );
    }

    #[test]
    fn a_huge_duration_does_not_overflow() {
        let clock = LlmTimeouts {
            deadline: Duration::MAX,
            ..LlmTimeouts::default()
        }
        .start();

        assert!(clock.deadline_at > Instant::now());
    }
}
