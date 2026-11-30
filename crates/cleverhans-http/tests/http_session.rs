//! The HTTP + NDJSON binding in process: every rule of spec §11's binding,
//! request by request, through the axum router.

use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, Response, StatusCode};
use futures_util::{FutureExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;

use cleverhans_core::JsonMap;
use cleverhans_core::agent::Agent;
use cleverhans_core::envelope::Context;
use cleverhans_core::error::{HandlerError, LlmError};
use cleverhans_core::registry::{ActionDef, BlockDef, ParamSource, ParamSpec, Registry, ValueType};
use cleverhans_core::seams::{
    ActionHandler, AuthzDecision, AuthzResolver, CompletionChunk, CompletionItem,
    CompletionRequest, CompletionStream, ContextParamResolver, LlmProvider,
};
use cleverhans_core::test_util::ScriptedLlm;
use cleverhans_http::{HttpBinding, NDJSON, PrincipalExtractor};

// --- The app under test --------------------------------------------------

/// The app's principal: who, and what they may do right now.
#[derive(Clone, Debug, PartialEq)]
struct User {
    id: String,
    may_archive: bool,
}

/// Reads `Authorization: Bearer <user>` or `Bearer <user>:readonly`, and
/// records every token it saw, in order.
#[derive(Default)]
struct BearerUser {
    seen: Mutex<Vec<String>>,
}

impl PrincipalExtractor<User> for BearerUser {
    fn extract(&self, headers: &HeaderMap) -> Result<User, StatusCode> {
        let token = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(StatusCode::UNAUTHORIZED)?;
        self.seen.lock().expect("lock").push(token.to_owned());
        let (id, readonly) = match token.split_once(':') {
            Some((id, "readonly")) => (id, true),
            _ => (token, false),
        };
        Ok(User {
            id: id.to_owned(),
            may_archive: !readonly,
        })
    }
}

struct Archive;

#[async_trait]
impl ActionHandler<User> for Archive {
    async fn execute(&self, _: &JsonMap, _: &User) -> Result<Value, HandlerError> {
        Ok(json!({"archived": true}))
    }
}

struct ByPermission;

#[async_trait]
impl AuthzResolver<User> for ByPermission {
    async fn authorize(&self, principal: &User, _: &str, _: &JsonMap) -> AuthzDecision {
        if principal.may_archive {
            AuthzDecision::Allow
        } else {
            AuthzDecision::Deny("may not archive".to_owned())
        }
    }
}

struct Selection;

impl ContextParamResolver for Selection {
    fn resolve(&self, _: &str, _: &ParamSpec, context: &Context) -> Option<Value> {
        context.selected_record_id.clone().map(Into::into)
    }
}

/// A model that starts a turn, then waits for the test to let it finish:
/// `Looking` streams at once, the rest (the proposal) after `release`.
struct GatedLlm {
    entered: Notify,
    gate: Arc<Semaphore>,
}

impl Default for GatedLlm {
    fn default() -> Self {
        Self {
            entered: Notify::new(),
            gate: Arc::new(Semaphore::new(0)),
        }
    }
}

impl GatedLlm {
    fn release(&self) {
        self.gate.add_permits(1);
    }
}

#[async_trait]
impl LlmProvider for GatedLlm {
    async fn complete(&self, _: CompletionRequest) -> Result<Vec<CompletionItem>, LlmError> {
        Err(LlmError::Provider("streaming only".to_owned()))
    }

    async fn complete_stream(&self, _: CompletionRequest) -> Result<CompletionStream, LlmError> {
        self.entered.notify_one();
        let gate = Arc::clone(&self.gate);
        let chunks = futures_util::stream::unfold(0u8, move |step| {
            let gate = Arc::clone(&gate);
            async move {
                let chunk = match step {
                    0 => CompletionChunk::TextDelta("Looking".to_owned()),
                    1 => {
                        gate.acquire().await.ok()?.forget();
                        CompletionChunk::TextDone
                    }
                    2 => CompletionChunk::ToolCall {
                        name: "record.archive".to_owned(),
                        arguments: JsonMap::new(),
                    },
                    _ => return None,
                };
                Some((Ok(chunk), step + 1))
            }
        });
        Ok(Box::pin(chunks))
    }
}

fn registry() -> Registry<User> {
    Registry::builder()
        .block(BlockDef {
            block_type: "confirm".to_owned(),
            slots: Vec::new(),
        })
        .action(
            ActionDef {
                id: "record.archive".to_owned(),
                description: "Archive the selected record".to_owned(),
                params: vec![ParamSpec {
                    name: "recordId".to_owned(),
                    description: String::new(),
                    ty: ValueType::String,
                    source: ParamSource::Context,
                    required: true,
                }],
                block_type: "confirm".to_owned(),
                mutates: false,
                authz_key: "record.archive".to_owned(),
                display: None,
            },
            Arc::new(Archive),
            None,
            None,
        )
        .build()
        .expect("valid registry")
}

fn agent_with(llm: Arc<dyn LlmProvider>) -> Arc<Agent<User>> {
    Arc::new(Agent::new(
        Arc::new(registry()),
        llm,
        Arc::new(ByPermission),
        Arc::new(Selection),
    ))
}

/// One archive proposal per user message, as many times as asked.
fn proposing_llm(turns: usize) -> Arc<dyn LlmProvider> {
    Arc::new(ScriptedLlm::new((0..turns).map(|_| {
        vec![
            CompletionItem::Text("Archiving it.".to_owned()),
            CompletionItem::ToolCall {
                name: "record.archive".to_owned(),
                arguments: JsonMap::new(),
            },
        ]
    })))
}

struct App {
    router: Router,
    extractor: Arc<BearerUser>,
}

fn app_with(
    agent: Arc<Agent<User>>,
    configure: impl FnOnce(HttpBinding<User>) -> HttpBinding<User>,
) -> App {
    let extractor = Arc::new(BearerUser::default());
    let binding = HttpBinding::new(agent, Arc::clone(&extractor) as Arc<_>, |user: &User| {
        user.id.clone()
    });
    App {
        router: configure(binding).router("/api/assistant/"),
        extractor,
    }
}

fn app() -> App {
    app_with(agent_with(proposing_llm(4)), |binding| binding)
}

// --- Requests ------------------------------------------------------------

fn init() -> Value {
    json!({
        "type": "init",
        "spec_version": "0.1.0-draft",
        "context": {"route": "/records/r-1", "selected_record_id": "r-1"},
    })
}

fn user_message(text: &str) -> Value {
    json!({"type": "user_message", "text": text, "client_msg_id": "c-1"})
}

fn post(path: &str, token: Option<&str>, body: impl Into<Body>) -> Request<Body> {
    let mut request = Request::post(path).header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(body.into()).expect("request")
}

fn events_path(session_id: &str) -> String {
    format!("/api/assistant/sessions/{session_id}/events")
}

impl App {
    async fn call(&self, request: Request<Body>) -> Response<Body> {
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("infallible router")
    }

    async fn create(&self, token: &str, init: &Value) -> Response<Body> {
        self.call(post(
            "/api/assistant/sessions",
            Some(token),
            init.to_string(),
        ))
        .await
    }

    async fn open(&self, token: &str) -> String {
        let response = self.create(token, &init()).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = json_body(response).await;
        body["session_id"].as_str().expect("session_id").to_owned()
    }

    async fn send(&self, token: &str, session_id: &str, message: &Value) -> Response<Body> {
        self.call(post(
            &events_path(session_id),
            Some(token),
            message.to_string(),
        ))
        .await
    }

    /// Sends a message and reads the whole NDJSON answer.
    async fn answer(&self, token: &str, session_id: &str, message: &Value) -> Vec<Value> {
        let response = self.send(token, session_id, message).await;
        assert_eq!(response.status(), StatusCode::OK);
        ndjson(response).await
    }
}

async fn body_bytes(response: Response<Body>) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec()
}

async fn json_body(response: Response<Body>) -> Value {
    serde_json::from_slice(&body_bytes(response).await).expect("JSON body")
}

async fn ndjson(response: Response<Body>) -> Vec<Value> {
    assert_eq!(
        response.headers().get("content-type").map(|v| v.as_bytes()),
        Some(NDJSON.as_bytes())
    );
    let text = String::from_utf8(body_bytes(response).await).expect("UTF-8");
    assert!(
        text.is_empty() || text.ends_with('\n'),
        "every line ends with a newline: {text:?}"
    );
    text.lines()
        .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
        .collect()
}

fn types(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect()
}

/// Reads answer lines as they arrive, across chunk boundaries.
struct LineReader {
    body: axum::body::BodyDataStream,
    buffer: String,
}

impl LineReader {
    fn new(response: Response<Body>) -> Self {
        Self {
            body: response.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    async fn next(&mut self) -> Option<Value> {
        loop {
            if let Some(end) = self.buffer.find('\n') {
                let line: String = self.buffer.drain(..=end).collect();
                return Some(serde_json::from_str(line.trim_end()).expect("JSON line"));
            }
            let chunk = tokio::time::timeout(Duration::from_secs(5), self.body.next())
                .await
                .expect("an answer line in time")?;
            self.buffer
                .push_str(std::str::from_utf8(&chunk.expect("chunk")).expect("UTF-8"));
        }
    }
}

// --- Creating a session --------------------------------------------------

#[tokio::test]
async fn creating_a_session_answers_201_with_an_opaque_session_id() {
    let app = app();

    let response = app.create("alex", &init()).await;

    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.headers().get("content-type").map(|v| v.as_bytes()),
        Some(&b"application/json"[..])
    );
    let body = json_body(response).await;
    let id = body["session_id"].as_str().expect("session_id");
    assert!(id.len() >= 32 && !id.contains("alex"), "{id}");
    assert!(
        id.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "URL-safe: {id}"
    );
}

#[tokio::test]
async fn two_sessions_of_one_user_get_different_ids() {
    let app = app();

    let first = app.open("alex").await;
    let second = app.open("alex").await;

    assert_ne!(first, second);
}

#[tokio::test]
async fn an_init_the_agent_refuses_is_answered_with_400_and_its_error_and_keeps_no_session() {
    let app = app_with(agent_with(proposing_llm(0)), |binding| {
        binding.max_sessions(1)
    });
    let old = json!({"type": "init", "spec_version": "9.9", "context": {"route": "/"}});

    let refused = app.create("alex", &old).await;
    let status = refused.status();
    let error = json_body(refused).await;
    let next = app.create("sam", &init()).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        (
            error["type"].as_str(),
            error["code"].as_str(),
            error["recoverable"].as_bool()
        ),
        (Some("error"), Some("unsupported_spec_version"), Some(false))
    );
    assert_eq!(
        next.status(),
        StatusCode::CREATED,
        "the refused session took no slot"
    );
}

#[tokio::test]
async fn a_body_that_is_not_an_init_is_answered_with_init_required() {
    let app = app();
    let bodies = [
        user_message("hi"),
        json!({"type": "frobnicate"}),
        json!({"type": "request_suggestion", "suggestion_id": "x", "request_id": "rq-1"}),
    ];

    for body in bodies {
        let response = app.create("alex", &body).await;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let error = json_body(response).await;
        assert_eq!(
            (error["code"].as_str(), error["recoverable"].as_bool()),
            (Some("init_required"), Some(false)),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_body_that_is_not_json_is_answered_with_malformed_event() {
    let app = app();

    let response = app
        .call(post("/api/assistant/sessions", Some("alex"), "not json"))
        .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error = json_body(response).await;
    assert_eq!(
        (error["code"].as_str(), error["recoverable"].as_bool()),
        (Some("malformed_event"), Some(true))
    );
}

// --- What every request passes -------------------------------------------

#[tokio::test]
async fn a_request_without_a_principal_is_refused_with_401() {
    let app = app();
    let id = app.open("alex").await;

    let create = app
        .call(post("/api/assistant/sessions", None, init().to_string()))
        .await;
    let send = app
        .call(post(
            &events_path(&id),
            None,
            user_message("hi").to_string(),
        ))
        .await;

    assert_eq!(create.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(send.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_body_that_is_not_declared_as_json_is_refused_with_415() {
    let app = app();
    let id = app.open("alex").await;
    let request = |path: &str, content_type: Option<&str>| {
        let mut request = Request::post(path).header("authorization", "Bearer alex");
        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }
        request
            .body(Body::from(init().to_string()))
            .expect("request")
    };

    let untyped = app.call(request("/api/assistant/sessions", None)).await;
    let text = app
        .call(request(&events_path(&id), Some("text/plain")))
        .await;
    let with_charset = app
        .call(request(
            "/api/assistant/sessions",
            Some("application/json; charset=utf-8"),
        ))
        .await;

    assert_eq!(untyped.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(text.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(with_charset.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused_with_413() {
    let app = app_with(agent_with(proposing_llm(1)), |binding| {
        binding.body_limit(256)
    });
    let id = app.open("alex").await;
    let long = user_message(&"x".repeat(300));

    let response = app.send("alex", &id, &long).await;
    let within = app.send("alex", &id, &user_message("archive it")).await;

    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(within.status(), StatusCode::OK);
}

// --- Sending messages ----------------------------------------------------

#[tokio::test]
async fn a_message_is_answered_with_its_server_messages_as_ndjson_in_order() {
    let app = app();
    let id = app.open("alex").await;

    let proposed = app.answer("alex", &id, &user_message("archive it")).await;
    let confirm = json!({"type": "confirm_action", "proposal_id": proposed.last().expect("proposal")["proposal_id"]});
    let confirmed = app.answer("alex", &id, &confirm).await;

    assert_eq!(
        types(&proposed),
        vec!["chat_message", "chat_message", "action_proposal"],
        "{proposed:?}"
    );
    assert_eq!(
        (
            &proposed[0]["done"],
            &proposed[1]["done"],
            &proposed[1]["text"]
        ),
        (&json!(false), &json!(true), &json!("Archiving it."))
    );
    assert_eq!(proposed[2]["params"], json!({"recordId": "r-1"}));
    assert_eq!(
        (
            confirmed[0]["type"].as_str(),
            confirmed[0]["state"].as_str()
        ),
        (Some("proposal_state_changed"), Some("executed"))
    );
}

#[tokio::test]
async fn an_answer_streams_while_the_agent_is_still_working() {
    let llm = Arc::new(GatedLlm::default());
    let app = app_with(agent_with(Arc::clone(&llm) as Arc<_>), |binding| binding);
    let id = app.open("alex").await;

    let response = app.send("alex", &id, &user_message("archive it")).await;
    let mut lines = LineReader::new(response);
    let first = lines
        .next()
        .await
        .expect("a first line before the turn ends");
    llm.release();
    let mut rest = Vec::new();
    while let Some(line) = lines.next().await {
        rest.push(line);
    }

    assert_eq!(
        (first["type"].as_str(), first["text"].as_str()),
        (Some("chat_message"), Some("Looking"))
    );
    assert_eq!(types(&rest), vec!["chat_message", "action_proposal"]);
}

#[tokio::test]
async fn a_message_of_an_unknown_type_is_answered_with_an_empty_body() {
    let app = app();
    let id = app.open("alex").await;

    let ignored = app
        .answer("alex", &id, &json!({"type": "frobnicate", "level": 3}))
        .await;
    let next = app.answer("alex", &id, &user_message("archive it")).await;

    assert_eq!(ignored, Vec::<Value>::new());
    assert_eq!(types(&next).last(), Some(&"action_proposal"));
}

#[tokio::test]
async fn a_malformed_message_is_answered_with_a_recoverable_error_and_the_session_continues() {
    let app = app();
    let id = app.open("alex").await;

    let response = app
        .call(post(&events_path(&id), Some("alex"), "not json"))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let malformed = ndjson(response).await;
    let next = app.answer("alex", &id, &user_message("archive it")).await;

    assert_eq!(
        malformed
            .iter()
            .map(|e| (e["code"].as_str(), e["recoverable"].as_bool()))
            .collect::<Vec<_>>(),
        vec![(Some("malformed_event"), Some(true))]
    );
    assert_eq!(types(&next).last(), Some(&"action_proposal"));
}

#[tokio::test]
async fn a_second_init_is_handled_like_the_frame_pump_handles_it() {
    let app = app();
    let id = app.open("alex").await;

    let again = app.answer("alex", &id, &init()).await;
    let next = app.answer("alex", &id, &user_message("archive it")).await;

    assert_eq!(again, Vec::<Value>::new());
    assert_eq!(types(&next).last(), Some(&"action_proposal"));
}

// --- Sessions that do not exist for the caller ---------------------------

#[tokio::test]
async fn an_unknown_session_is_404_without_a_body() {
    let app = app();

    let response = app.send("alex", &"0".repeat(64), &user_message("hi")).await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(body_bytes(response).await.is_empty());
}

#[tokio::test]
async fn a_session_of_another_owner_is_404_like_an_unknown_one() {
    let app = app();
    let id = app.open("alex").await;

    let response = app.send("sam", &id, &user_message("archive it")).await;
    let owner = app.send("alex", &id, &user_message("archive it")).await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(body_bytes(response).await.is_empty());
    assert_eq!(owner.status(), StatusCode::OK, "the session is untouched");
}

#[tokio::test(start_paused = true)]
async fn an_idle_session_expires() {
    let app = app_with(agent_with(proposing_llm(1)), |binding| {
        binding.idle_timeout(Duration::from_secs(60))
    });
    let kept = app.open("alex").await;
    let dropped = app.open("alex").await;

    tokio::time::sleep(Duration::from_secs(40)).await;
    let used = app
        .answer("alex", &kept, &json!({"type": "frobnicate"}))
        .await;
    tokio::time::sleep(Duration::from_secs(40)).await;

    assert_eq!(used, Vec::<Value>::new());
    assert_eq!(
        app.send("alex", &dropped, &user_message("hi"))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.send("alex", &kept, &user_message("archive it"))
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn creating_one_more_session_than_the_owner_cap_removes_the_least_recently_used() {
    let app = app_with(agent_with(proposing_llm(0)), |binding| {
        binding.max_sessions_per_owner(2)
    });
    let first = app.open("alex").await;
    let second = app.open("alex").await;
    let other = app.open("sam").await;
    let unknown = json!({"type": "frobnicate"});
    app.answer("alex", &first, &unknown).await;

    let third = app.open("alex").await;

    assert_eq!(
        app.send("alex", &second, &unknown).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.send("alex", &first, &unknown).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app.send("alex", &third, &unknown).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        app.send("sam", &other, &unknown).await.status(),
        StatusCode::OK,
        "another owner's sessions do not count"
    );
}

#[tokio::test]
async fn a_full_binding_refuses_a_new_session_with_503() {
    let app = app_with(agent_with(proposing_llm(0)), |binding| {
        binding.max_sessions(2)
    });
    app.open("alex").await;
    app.open("sam").await;

    let response = app.create("kim", &init()).await;

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

// --- The end of a session ------------------------------------------------

#[tokio::test]
async fn a_non_recoverable_error_ends_the_session_and_later_requests_get_404() {
    let app = app();
    let id = app.open("alex").await;
    let old = json!({"type": "init", "spec_version": "9.9", "context": {"route": "/"}});

    let ended = app.answer("alex", &id, &old).await;
    let later = app.send("alex", &id, &user_message("archive it")).await;

    assert_eq!(
        ended
            .iter()
            .map(|e| (e["code"].as_str(), e["recoverable"].as_bool()))
            .collect::<Vec<_>>(),
        vec![(Some("unsupported_spec_version"), Some(false))]
    );
    assert_eq!(later.status(), StatusCode::NOT_FOUND);
}

// --- Order and principals ------------------------------------------------

#[tokio::test]
async fn concurrent_messages_to_one_session_are_handled_one_at_a_time_in_arrival_order() {
    let llm = Arc::new(GatedLlm::default());
    let app = app_with(agent_with(Arc::clone(&llm) as Arc<_>), |binding| binding);
    let id = app.open("alex").await;
    let update = |seq: u64| {
        json!({
            "type": "context_update",
            "context": {"route": "/elsewhere"},
            "context_seq": seq,
        })
    };

    // A holds the session: its turn waits on the gate.
    let first = app.send("alex", &id, &user_message("archive it")).await;
    llm.entered.notified().await;
    // B, C and D arrive in this order while A runs; each waits.
    let updates = [update(1), update(2), update(3)];
    let mut second = pin!(app.send("alex", &id, &updates[0]));
    let mut third = pin!(app.send("alex", &id, &updates[1]));
    let mut fourth = pin!(app.send("alex", &id, &updates[2]));
    assert!((&mut second).now_or_never().is_none(), "B waits for A");
    assert!((&mut third).now_or_never().is_none(), "C waits for A");
    assert!((&mut fourth).now_or_never().is_none(), "D waits for A");
    llm.release();
    let first = ndjson(first).await;
    let (second, third, fourth) = tokio::join!(second, third, fourth);
    let (second, third, fourth) = (
        ndjson(second).await,
        ndjson(third).await,
        ndjson(fourth).await,
    );

    assert_eq!(types(&first).last(), Some(&"action_proposal"));
    // B ran after A's turn: the route change expired A's proposal.
    assert_eq!(
        (
            second.len(),
            second[0]["type"].as_str(),
            second[0]["state"].as_str()
        ),
        (1, Some("proposal_state_changed"), Some("expired"))
    );
    // C and D ran after B, in order: no update was stale.
    assert_eq!((third, fourth), (Vec::new(), Vec::new()));
}

#[tokio::test]
async fn the_principal_of_every_request_replaces_the_sessions_principal() {
    let app = app();
    let id = app.open("alex").await;
    let proposed = app.answer("alex", &id, &user_message("archive it")).await;
    let proposal_id = proposed.last().expect("proposal")["proposal_id"].clone();

    // The same user, whose permission was withdrawn since the proposal.
    let confirmed = app
        .answer(
            "alex:readonly",
            &id,
            &json!({"type": "confirm_action", "proposal_id": proposal_id}),
        )
        .await;

    assert_eq!(
        (
            confirmed[0]["type"].as_str(),
            confirmed[0]["state"].as_str()
        ),
        (Some("proposal_state_changed"), Some("expired")),
        "{confirmed:?}"
    );
    assert_eq!(
        *app.extractor.seen.lock().expect("lock"),
        vec!["alex", "alex", "alex:readonly"],
        "one extraction per request"
    );
}

#[tokio::test]
async fn a_message_runs_to_completion_when_the_client_goes_away() {
    let llm = Arc::new(GatedLlm::default());
    let app = app_with(agent_with(Arc::clone(&llm) as Arc<_>), |binding| binding);
    let id = app.open("alex").await;

    let response = app.send("alex", &id, &user_message("archive it")).await;
    let mut lines = LineReader::new(response);
    lines.next().await.expect("first line");
    drop(lines);
    llm.release();
    let confirmed = app
        .answer(
            "alex",
            &id,
            &json!({"type": "confirm_action", "proposal_id": "prop-1"}),
        )
        .await;

    assert_eq!(
        confirmed[0]["state"].as_str(),
        Some("executed"),
        "the abandoned turn still made its proposal: {confirmed:?}"
    );
}

// --- Telemetry and logs --------------------------------------------------

type Event = (std::thread::ThreadId, String, Vec<(String, String)>);

/// Every event any target emits, with the thread that emitted it, its
/// target and its `field=value` pairs. One global subscriber for the whole
/// test binary: thread-local subscribers race on tracing's callsite cache
/// when tests run in parallel. Each test runs on its own thread (a
/// current-thread runtime), so it reads only its own events.
#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<Event>>>);

impl Recorded {
    fn mine(&self) -> Vec<(String, Vec<(String, String)>)> {
        let me = std::thread::current().id();
        self.0
            .lock()
            .expect("lock")
            .iter()
            .filter(|(thread, _, _)| *thread == me)
            .map(|(_, target, fields)| (target.clone(), fields.clone()))
            .collect()
    }

    fn session_closes(&self) -> Vec<String> {
        self.mine()
            .into_iter()
            .filter(|(target, _)| target == "cleverhans::telemetry::session")
            .filter(|(_, fields)| fields.iter().any(|(k, v)| k == "phase" && v == "closed"))
            .filter_map(|(_, fields)| {
                fields
                    .into_iter()
                    .find(|(k, _)| k == "reason")
                    .map(|(_, v)| v)
            })
            .collect()
    }

    fn contains(&self, needle: &str) -> bool {
        self.mine().iter().any(|(_, fields)| {
            fields
                .iter()
                .any(|(key, value)| key.contains(needle) || value.contains(needle))
        })
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Recorded {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Fields(Vec<(String, String)>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push((field.name().to_owned(), format!("{value:?}")));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push((field.name().to_owned(), value.to_owned()));
            }
        }
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        self.0.lock().expect("lock").push((
            std::thread::current().id(),
            event.metadata().target().to_owned(),
            fields.0,
        ));
    }
}

fn record() -> Recorded {
    use tracing_subscriber::layer::SubscriberExt;

    static RECORDED: std::sync::OnceLock<Recorded> = std::sync::OnceLock::new();
    RECORDED
        .get_or_init(|| {
            let recorded = Recorded::default();
            let subscriber = tracing_subscriber::registry().with(recorded.clone());
            tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
            recorded
        })
        .clone()
}

#[tokio::test(start_paused = true)]
async fn the_sweep_removes_expired_sessions_without_a_request() {
    let recorded = record();
    let app = app_with(agent_with(proposing_llm(0)), |binding| {
        binding.idle_timeout(Duration::from_secs(60))
    });
    app.open("alex").await;

    tokio::time::sleep(Duration::from_secs(200)).await;

    assert_eq!(recorded.session_closes(), vec!["expired"]);
}

#[tokio::test]
async fn a_session_that_ends_reports_its_reason_once() {
    let recorded = record();
    let app = app();
    let id = app.open("alex").await;
    let old = json!({"type": "init", "spec_version": "9.9", "context": {"route": "/"}});

    app.answer("alex", &id, &old).await;
    let refused = app.create("alex", &old).await;

    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        recorded.session_closes(),
        vec!["unsupported_spec_version"],
        "a refused create opened no session"
    );
}

#[tokio::test]
async fn no_message_content_and_no_session_id_reaches_the_logs() {
    let recorded = record();
    let app = app();
    let id = app.open("alex").await;

    app.answer("alex", &id, &user_message("canary-7f3a archive it"))
        .await;
    app.call(post(
        &events_path(&id),
        Some("alex"),
        r#"{"type":"user_message","text":"canary-7f3a"}"#,
    ))
    .await;

    assert!(
        !recorded.contains("canary-7f3a"),
        "message content was logged"
    );
    assert!(!recorded.contains(&id), "the session id was logged");
}
