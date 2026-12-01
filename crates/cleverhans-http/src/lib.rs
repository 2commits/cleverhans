//! Axum adapter for the HTTP + NDJSON binding of the CleverHans envelope
//! (spec §11). This is the binding `@cleverhans/react`'s
//! `createHttpTransport` speaks. Choose it over the WebSocket binding when
//! the browser reaches the backend only through a server-side proxy that
//! forwards plain HTTP requests and cannot carry a WebSocket upgrade, or
//! when the app must authenticate every request (a token refreshed while
//! the session lives).
//!
//! Two routes under a base path (for example `/api/assistant`):
//!
//! - `POST {base}/sessions` — the body is the `Init` message. `201` with
//!   `{"session_id": "…"}` when the agent accepts it; `400` with the agent's
//!   `Error` message as the body when it does not.
//! - `POST {base}/sessions/{session_id}/events` — the body is one client
//!   message. `200`, `Content-Type: application/x-ndjson`: every server
//!   message the agent emits for it, one JSON object per line, streamed as
//!   it is produced. `404` without detail for a session that does not
//!   exist, has expired, has ended or belongs to someone else.
//!
//! The per-message protocol rules (decoding, unknown message types,
//! init-first, malformed messages, the end of a session after a
//! non-recoverable error) are `cleverhans-ws-core`'s [`FramePump`], the
//! same state machine the WebSocket binding and the FFI bindings drive.
//!
//! **Authentication on every request.** The principal is extracted from
//! each request, never stored from the first one only. A session belongs to
//! the owner key ([`HttpBinding::new`]'s `owner_key`) of the request that
//! created it; a request with another owner key gets `404`. Otherwise the
//! fresh principal replaces the session's principal before the message is
//! handled, so a refreshed credential or a changed permission applies at
//! once.
//!
//! **Sessions live in memory**, in this process: with more than one backend
//! instance, route a session's requests to the instance that created it.
//! The store holds the principal value and the owner key, nothing else of
//! the request: give the principal type no token the app does not need
//! after authentication.
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use axum::Router;
//! # #[derive(Clone)] struct MyUser { id: String }
//! # fn app(agent: Arc<cleverhans_core::agent::Agent<MyUser>>, auth_layer: axum::Extension<MyUser>) -> Router {
//! use cleverhans_http::HttpBinding;
//!
//! Router::new()
//!     .merge(
//!         HttpBinding::from_extension(agent, |user: &MyUser| user.id.clone())
//!             .router("/api/assistant"),
//!     )
//!     .layer(auth_layer) // your existing middleware inserts MyUser on every request
//! # }
//! ```

mod store;

use std::convert::Infallible;
use std::fmt::Write as _;
use std::sync::{Arc, Once};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};

use cleverhans_core::agent::Agent;
use cleverhans_ws_core::{FrameOutcome, FramePump};

pub use cleverhans_ws::{AsyncPrincipalExtractor, PrincipalExtractor};

use crate::store::{Limits, Store, StoreFull};

/// The media type of an answer to a client message: newline-delimited
/// JSON, one server message per line.
pub const NDJSON: &str = "application/x-ndjson";

/// How long a session may go unused before it expires, by default: 30
/// minutes.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How many sessions one owner may hold, by default. Creating one more
/// removes that owner's least recently used session.
pub const DEFAULT_MAX_SESSIONS_PER_OWNER: usize = 5;

/// How many sessions the binding holds at most, by default. When it holds
/// that many live sessions, creating one more is refused with `503`.
pub const DEFAULT_MAX_SESSIONS: usize = 10_000;

/// The largest request body the binding reads, by default: 64 KiB.
pub const DEFAULT_BODY_LIMIT: usize = 64 * 1024;

/// Random bytes in a session ID (256 bits, written as 64 hex digits).
const SESSION_ID_BYTES: usize = 32;

/// Answer lines buffered between the agent and a slow reader.
const ANSWER_BUFFER: usize = 32;

/// The sweep runs at half the idle timeout, within these bounds.
const MIN_SWEEP_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Maps a principal to the key that tells whose session it is.
type OwnerKey<P> = Arc<dyn Fn(&P) -> String + Send + Sync>;

/// Where the principal of a request comes from.
enum Principals<P> {
    Headers(Arc<dyn PrincipalExtractor<P>>),
    AsyncHeaders(Arc<dyn AsyncPrincipalExtractor<P>>),
    Extension(fn(&Extensions) -> Option<P>),
}

impl<P> Principals<P> {
    async fn extract(&self, parts: &Parts) -> Result<P, StatusCode> {
        match self {
            Self::Headers(extractor) => extractor.extract(&parts.headers),
            Self::AsyncHeaders(extractor) => extractor.extract(&parts.headers).await,
            Self::Extension(get) => get(&parts.extensions).ok_or(StatusCode::UNAUTHORIZED),
        }
    }
}

/// Builds the router of the HTTP + NDJSON binding for an app's principal
/// type `P`. The principal source and the owner key are required; the
/// limits have defaults.
pub struct HttpBinding<P> {
    agent: Arc<Agent<P>>,
    principals: Principals<P>,
    owner_key: OwnerKey<P>,
    idle_timeout: Duration,
    max_sessions_per_owner: usize,
    max_sessions: usize,
    body_limit: usize,
}

impl<P: Send + Sync + 'static> HttpBinding<P> {
    /// A binding that maps each request's headers (cookie, bearer token, …)
    /// to the principal with a [`PrincipalExtractor`] — the same trait the
    /// WebSocket binding uses.
    ///
    /// `owner_key` tells whose session a principal opens: two requests
    /// whose principals give the same key are the same principal. Return a
    /// stable identity, such as the user ID — never a token, which changes
    /// when it is refreshed.
    pub fn new(
        agent: Arc<Agent<P>>,
        principals: Arc<dyn PrincipalExtractor<P>>,
        owner_key: impl Fn(&P) -> String + Send + Sync + 'static,
    ) -> Self {
        Self::with_source(agent, Principals::Headers(principals), owner_key)
    }

    /// A binding whose principal comes from an
    /// [`AsyncPrincipalExtractor`] — for verifications that await, such as
    /// a session-store read.
    pub fn new_async(
        agent: Arc<Agent<P>>,
        principals: Arc<dyn AsyncPrincipalExtractor<P>>,
        owner_key: impl Fn(&P) -> String + Send + Sync + 'static,
    ) -> Self {
        Self::with_source(agent, Principals::AsyncHeaders(principals), owner_key)
    }

    /// A binding that takes the principal from the request's
    /// [extensions](axum::Extension), where the app's own auth middleware
    /// put it. A request that arrives without one is refused with `401`.
    pub fn from_extension(
        agent: Arc<Agent<P>>,
        owner_key: impl Fn(&P) -> String + Send + Sync + 'static,
    ) -> Self
    where
        P: Clone,
    {
        Self::with_source(
            agent,
            Principals::Extension(|extensions| extensions.get::<P>().cloned()),
            owner_key,
        )
    }

    fn with_source(
        agent: Arc<Agent<P>>,
        principals: Principals<P>,
        owner_key: impl Fn(&P) -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            agent,
            principals,
            owner_key: Arc::new(owner_key),
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            max_sessions_per_owner: DEFAULT_MAX_SESSIONS_PER_OWNER,
            max_sessions: DEFAULT_MAX_SESSIONS,
            body_limit: DEFAULT_BODY_LIMIT,
        }
    }

    /// How long a session may go unused before it expires (default
    /// [`DEFAULT_IDLE_TIMEOUT`]). A session is in use while a request waits
    /// for it or runs a message on it.
    #[must_use]
    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// How many sessions one owner may hold (default
    /// [`DEFAULT_MAX_SESSIONS_PER_OWNER`], at least 1). Creating one more
    /// removes that owner's least recently used session, whose next request
    /// gets `404`.
    #[must_use]
    pub fn max_sessions_per_owner(mut self, max: usize) -> Self {
        self.max_sessions_per_owner = max;
        self
    }

    /// How many sessions the binding holds at most (default
    /// [`DEFAULT_MAX_SESSIONS`]). When it holds that many live sessions,
    /// creating one more is refused with `503`.
    #[must_use]
    pub fn max_sessions(mut self, max: usize) -> Self {
        self.max_sessions = max;
        self
    }

    /// The largest request body the binding reads, in bytes (default
    /// [`DEFAULT_BODY_LIMIT`]). A larger body is refused with `413`.
    #[must_use]
    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    /// The router serving `POST {base}/sessions` and
    /// `POST {base}/sessions/{session_id}/events`. Merge it into the app's
    /// axum router. `base` is a path such as `/api/assistant`; a trailing
    /// `/` is ignored.
    ///
    /// The router starts a task on the ambient tokio runtime at its first
    /// request that removes expired sessions at half the idle timeout
    /// (between 10 ms and 60 s); the task ends after the router is
    /// dropped.
    pub fn router(self, base: &str) -> Router {
        let base = base.trim_end_matches('/');
        let state = Arc::new(BindingState {
            agent: self.agent,
            principals: self.principals,
            owner_key: self.owner_key,
            body_limit: self.body_limit,
            store: Arc::new(Store::new(Limits {
                idle_timeout: self.idle_timeout,
                per_owner: self.max_sessions_per_owner,
                total: self.max_sessions,
            })),
            sweep_every: (self.idle_timeout / 2).clamp(MIN_SWEEP_INTERVAL, MAX_SWEEP_INTERVAL),
            sweeper: Once::new(),
        });
        Router::new()
            .route(&format!("{base}/sessions"), post(create_session::<P>))
            .route(
                &format!("{base}/sessions/{{session_id}}/events"),
                post(send_message::<P>),
            )
            .with_state(state)
    }
}

struct BindingState<P> {
    agent: Arc<Agent<P>>,
    principals: Principals<P>,
    owner_key: OwnerKey<P>,
    body_limit: usize,
    store: Arc<Store<P>>,
    sweep_every: Duration,
    sweeper: Once,
}

impl<P: Send + Sync + 'static> BindingState<P> {
    /// Starts the periodic sweep once, on the runtime that serves the
    /// router. It holds the store weakly, so it ends with the router.
    fn start_sweeper(&self) {
        self.sweeper.call_once(|| {
            let store = Arc::downgrade(&self.store);
            let every = self.sweep_every;
            tokio::spawn(async move {
                let mut ticks = tokio::time::interval(every);
                ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    let Some(store) = store.upgrade() else {
                        return;
                    };
                    store.sweep(Instant::now());
                }
            });
        });
    }

    /// The checks every request passes before its message is read:
    /// the principal (on every request), the media type, the body limit.
    async fn admit(&self, request: Request) -> Result<(P, Bytes), StatusCode> {
        self.start_sweeper();
        let (parts, body) = request.into_parts();
        let principal = self.principals.extract(&parts).await?;
        if !is_json(&parts.headers) {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let body = read_body(body, self.body_limit).await?;
        Ok((principal, body))
    }
}

/// Whether the request declares a JSON body (`application/json`, with or
/// without parameters such as `charset`).
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

async fn read_body(body: Body, limit: usize) -> Result<Bytes, StatusCode> {
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) if err.is::<LengthLimitError>() => Err(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => Err(StatusCode::BAD_REQUEST),
    }
}

/// A session ID: 256 random bits from the operating system, as hex. Never
/// derived from the principal.
fn new_session_id() -> Option<String> {
    let mut bytes = [0u8; SESSION_ID_BYTES];
    getrandom::fill(&mut bytes).ok()?;
    let mut id = String::with_capacity(SESSION_ID_BYTES * 2);
    for byte in bytes {
        let _ = write!(id, "{byte:02x}");
    }
    Some(id)
}

fn json_response(status: StatusCode, json: String) -> Response {
    (
        status,
        [
            (CONTENT_TYPE, "application/json"),
            (CACHE_CONTROL, "no-store"),
        ],
        json,
    )
        .into_response()
}

/// `POST {base}/sessions`: opens a session with the `Init` in the body.
async fn create_session<P: Send + Sync + 'static>(
    State(state): State<Arc<BindingState<P>>>,
    request: Request,
) -> Response {
    let (principal, body) = match state.admit(request).await {
        Ok(admitted) => admitted,
        Err(refusal) => return refusal.into_response(),
    };
    let owner = (state.owner_key)(&principal);
    let mut pump = FramePump::new(principal);
    let mut answers: Vec<String> = Vec::new();
    pump.handle_opening_frame(&state.agent, &body, &mut |json: String| {
        answers.push(json);
        true
    })
    .await;
    if pump.is_closed() || !pump.is_initialized() {
        // The agent's answer: `init_required`, `malformed_event`,
        // `unsupported_spec_version`. No session is kept.
        return match answers.pop() {
            Some(error) => json_response(StatusCode::BAD_REQUEST, error),
            None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    if !answers.is_empty() {
        tracing::warn!(
            count = answers.len(),
            "the agent answered an accepted init; this binding does not deliver those messages"
        );
    }
    let Some(id) = new_session_id() else {
        tracing::error!("no randomness for a session id");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match state.store.insert(id.clone(), owner, pump, Instant::now()) {
        Ok(()) => {
            tracing::debug!("http session opened");
            json_response(
                StatusCode::CREATED,
                serde_json::json!({ "session_id": id }).to_string(),
            )
        }
        Err(StoreFull) => {
            tracing::warn!("http session store full; refusing a new session");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// `POST {base}/sessions/{session_id}/events`: one client message, answered
/// with the server messages it produces, streamed as NDJSON.
async fn send_message<P: Send + Sync + 'static>(
    State(state): State<Arc<BindingState<P>>>,
    Path(session_id): Path<String>,
    request: Request,
) -> Response {
    let (principal, body) = match state.admit(request).await {
        Ok(admitted) => admitted,
        Err(refusal) => return refusal.into_response(),
    };
    let owner = (state.owner_key)(&principal);
    let Some(pump) = state.store.checkout(&session_id, &owner, Instant::now()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Messages of one session are handled one at a time, in the order the
    // requests got here: the mutex is fair.
    let mut session = Arc::clone(&pump).lock_owned().await;
    // The session may have ended, expired or been evicted while this
    // request waited.
    if session.is_closed() || !state.store.holds(&session_id, &pump) {
        return StatusCode::NOT_FOUND.into_response();
    }
    drop(pump);
    session.replace_principal(principal);

    let (mut tx, rx) = mpsc::channel::<String>(ANSWER_BUFFER);
    let agent = Arc::clone(&state.agent);
    let store = Arc::clone(&state.store);
    // The message runs to completion even when the client goes away (a
    // confirm that executes must not be cut off halfway); its answer is
    // then dropped and the session continues.
    tokio::spawn(async move {
        match session.handle_bytes(&agent, &body, &mut tx).await {
            FrameOutcome::Closed(end) => store.end(&session_id, end.telemetry_reason()),
            FrameOutcome::Continue | FrameOutcome::ReceiverGone => {
                store.touch(&session_id, Instant::now());
            }
        }
        // `session` (the lock) is released here, after an ended session
        // left the store, so a waiting request finds it gone.
    });
    let lines = futures_util::stream::unfold(rx, |mut rx| async move {
        let json = rx.recv().await?;
        Some((Ok::<_, Infallible>(json + "\n"), rx))
    });
    (
        StatusCode::OK,
        [(CONTENT_TYPE, NDJSON), (CACHE_CONTROL, "no-store")],
        Body::from_stream(lines),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_id_is_256_random_bits_in_hex() {
        let first = new_session_id().expect("randomness");
        let second = new_session_id().expect("randomness");

        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn json_with_parameters_is_json() {
        let accepted = [
            "application/json",
            "application/json; charset=utf-8",
            "Application/JSON",
        ];
        let refused = ["text/plain", "application/x-ndjson", "application/jsonx"];

        let check = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, value.parse().expect("header value"));
            is_json(&headers)
        };

        assert!(accepted.iter().all(|value| check(value)));
        assert!(!refused.iter().any(|value| check(value)));
        assert!(!is_json(&HeaderMap::new()));
    }
}
