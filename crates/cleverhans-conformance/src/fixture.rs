//! Serde model of fixture + vector files, and the scripted seams that turn
//! fixture data into a runnable [`Agent`].

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use cleverhans_core::JsonMap;
use cleverhans_core::agent::Agent;
use cleverhans_core::envelope::DryRunPreview;
use cleverhans_core::error::{HandlerError, LlmError};
use cleverhans_core::registry::RegistryBuilder;
use cleverhans_core::schema::RegistrySchema;
use cleverhans_core::seams::{
    ActionHandler, AuthzDecision, AuthzResolver, ChatRole, CompletionItem, CompletionRequest,
    DryRunHandler, LlmProvider, SlotBuilder, ViewReader,
};

// Moved to their single home in `cleverhans-core`; re-exported here so
// fixture files and downstream re-exports (`cleverhans-ffi`) are unchanged.
pub use cleverhans_core::declarative::{DeclarativeSlots, LlmItem, SlotScript};

/// The principal every vector runs as. Identity semantics are asserted via
/// the execution log; authorization is scripted, so no per-user modeling.
#[derive(Clone)]
pub struct VectorPrincipal;

/// A registry fixture: the declarative registry document plus per-action
/// seam scripts (which cannot live inside `ActionDef` — the schema rejects
/// unknown fields by design).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    /// Fixture name, referenced by vectors.
    pub name: String,
    /// The registry document, exactly the spec §4 serialization.
    pub registry: RegistrySchema,
    /// Seam scripts keyed by action ID. Every action MUST have an entry.
    pub scripts: BTreeMap<String, ActionScript>,
    /// View reader scripts keyed by view ID (spec §4.4, §9.9). Every view
    /// of the registry MUST have an entry.
    #[serde(default)]
    pub views: BTreeMap<String, ViewScript>,
}

impl Fixture {
    /// Whether the fixture's registry declares at least one view. Runners
    /// whose binding has no view readers skip such fixtures, visibly.
    #[must_use]
    pub fn declares_views(&self) -> bool {
        !self.registry.views.is_empty()
    }
}

/// Scripted seam behavior for one view: what its reader returns.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewScript {
    /// Reader behavior, by call count like `dry_run`.
    pub read: ReadScript,
}

/// One reader behavior.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadBehavior {
    /// Succeed with this data.
    Return(Value),
    /// Fail with `HandlerError::Rejected`.
    Fail(String),
}

/// A single reader behavior, or a per-call sequence with `then` as the
/// tail — the same call-count semantics as [`DryRunScript`].
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ReadScript {
    /// Same behavior on every call.
    One(ReadBehavior),
    /// Indexed by call count, falling back to `then`.
    Sequence {
        /// Behavior for call *n*.
        sequence: Vec<ReadBehavior>,
        /// Behavior after the sequence is exhausted.
        then: ReadBehavior,
    },
}

/// Scripted seam behaviors for one action.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionScript {
    /// Handler behavior.
    pub handler: HandlerScript,
    /// Dry-run behavior; required when the action mutates.
    #[serde(default)]
    pub dry_run: Option<DryRunScript>,
    /// Slot builder script; absent → empty slots.
    #[serde(default)]
    pub slots: Option<BTreeMap<String, SlotScript>>,
}

/// `{"return": <json>}` or `{"fail": "<message>"}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandlerScript {
    /// Succeed with this result.
    Return(Value),
    /// Fail with `HandlerError::Rejected`.
    Fail(String),
}

/// One dry-run behavior.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DryRunBehavior {
    /// Succeed with this preview.
    Preview(DryRunPreview),
    /// Fail with `HandlerError::Rejected`.
    Fail(String),
}

/// A single behavior, or a per-call sequence (propose-time call, then
/// confirm-time call, …) with `then` as the tail.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum DryRunScript {
    /// Same behavior on every call.
    One(DryRunBehavior),
    /// Indexed by call count, falling back to `then`.
    Sequence {
        /// Behavior for call *n*.
        sequence: Vec<DryRunBehavior>,
        /// Behavior after the sequence is exhausted.
        then: DryRunBehavior,
    },
}

/// `"allow"` or `{"deny": "<reason>"}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthzBehavior {
    /// Permit.
    Allow,
    /// Deny with reason.
    Deny(String),
}

/// Authz script: a default for every call, or a per-call sequence.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AuthzScript {
    /// Same decision on every call.
    Default {
        /// The decision.
        default: AuthzBehavior,
    },
    /// Indexed by call count (propose-time, confirm-time, …), falling back
    /// to `then`.
    Sequence {
        /// Behavior for call *n*.
        sequence: Vec<AuthzBehavior>,
        /// Behavior after the sequence is exhausted.
        then: AuthzBehavior,
    },
}

impl Default for AuthzScript {
    fn default() -> Self {
        Self::Default {
            default: AuthzBehavior::Allow,
        }
    }
}

/// One agent-layer step.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// A client event to send (may contain `$ref` directives).
    Send(Value),
    /// Expected server events since the last `send`, after normalization.
    Expect(Vec<Value>),
}

/// One binding-layer inbound frame.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Frame {
    /// A JSON object, serialized by the runner.
    Json(Value),
    /// A verbatim string (malformed-frame vectors).
    Raw(String),
}

/// An expected handler invocation.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExecutionExpectation {
    /// The executed action.
    pub action_id: String,
    /// The exact params the handler received.
    pub params: JsonMap,
}

/// An expected view read: the reader of `view_id` ran with these params.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReadExpectation {
    /// The view whose reader ran.
    pub view_id: String,
    /// The exact params the reader received.
    pub params: JsonMap,
}

/// Assertions over one model invocation's request (`expect_llm`). Every
/// field is optional; an empty object asserts only that the invocation
/// happened.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmExpectation {
    /// The exact set of tool names offered, in any order.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    /// Each string occurs in the content of at least one message whose
    /// role is not `system`, and in no `system` message: data shown to the
    /// model apart from its instructions.
    #[serde(default)]
    pub shown: Vec<String>,
    /// Each string occurs in no message of the request.
    #[serde(default)]
    pub not_shown: Vec<String>,
}

impl LlmExpectation {
    /// Checks one recorded request.
    ///
    /// # Errors
    ///
    /// A description of the first assertion that fails.
    pub fn check(&self, request: &CompletionRequest) -> Result<(), String> {
        if let Some(tools) = &self.tools {
            let mut want: Vec<&str> = tools.iter().map(String::as_str).collect();
            let mut got: Vec<&str> = request.tools.iter().map(|t| t.name.as_str()).collect();
            want.sort_unstable();
            got.sort_unstable();
            if want != got {
                return Err(format!("tools: expected {want:?}, offered {got:?}"));
            }
        }
        let in_role = |needle: &str, system: bool| {
            request.messages.iter().any(|turn| {
                (turn.role == ChatRole::System) == system && turn.content.contains(needle)
            })
        };
        for needle in &self.shown {
            if !in_role(needle, false) {
                return Err(format!("shown: `{needle}` is in no non-system message"));
            }
            if in_role(needle, true) {
                return Err(format!("shown: `{needle}` is in a system message"));
            }
        }
        for needle in &self.not_shown {
            if in_role(needle, false) || in_role(needle, true) {
                return Err(format!("not_shown: `{needle}` was shown to the model"));
            }
        }
        Ok(())
    }
}

/// Which loop drives the vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// Envelope events through `Agent::handle`, stepped send/expect.
    Agent,
    /// Raw text frames through the JSON-frame session loop.
    Binding,
}

/// One conformance vector.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vector {
    /// Vector name (file stem by convention).
    pub name: String,
    /// What the vector asserts.
    #[serde(default)]
    pub description: String,
    /// Spec section references.
    #[serde(default)]
    pub spec: Vec<String>,
    /// Driving layer.
    pub layer: Layer,
    /// Fixture name (resolved against `spec/vectors/fixtures/`).
    pub fixture: String,
    /// Scripted model output: one item list per LLM invocation.
    #[serde(default)]
    pub llm: Vec<Vec<LlmItem>>,
    /// Scripted authorization.
    #[serde(default)]
    pub authz: AuthzScript,
    /// Agent-layer steps.
    #[serde(default)]
    pub steps: Vec<Step>,
    /// Binding-layer frames.
    #[serde(default)]
    pub frames: Vec<Frame>,
    /// Binding-layer expected events (flat, after normalization).
    #[serde(default)]
    pub expect: Vec<Value>,
    /// Binding layer: the session has ended by the last frame (a
    /// non-recoverable error, spec §6.3); `false` asserts it has not. Frames
    /// after the end are still fed and must produce no events.
    #[serde(default)]
    pub expect_close: bool,
    /// Exact ordered handler-invocation log; `[]` asserts nothing executed.
    #[serde(default)]
    pub executions: Option<Vec<ExecutionExpectation>>,
    /// Exact ordered view-reader invocation log; `[]` asserts nothing was
    /// read.
    #[serde(default)]
    pub view_reads: Option<Vec<ReadExpectation>>,
    /// One entry per model invocation, in order: assertions over what the
    /// model was shown. The count must match the invocations exactly.
    #[serde(default)]
    pub expect_llm: Option<Vec<LlmExpectation>>,
    /// Keep `done: false` chat deltas instead of dropping them.
    #[serde(default)]
    pub keep_deltas: bool,
    /// Event types filtered out entirely before matching.
    #[serde(default)]
    pub ignore_types: Vec<String>,
    /// Per-binding directives (e.g. `{"grpc": "skip"}`), for adapters.
    #[serde(default)]
    pub bindings: BTreeMap<String, String>,
}

/// Recorded handler invocations, shared with the runner for the
/// `executions` assertion.
pub type ExecutionLog = Arc<Mutex<Vec<ExecutionExpectation>>>;

/// Recorded view-reader invocations, shared with the runner for the
/// `view_reads` assertion.
pub type ReadLog = Arc<Mutex<Vec<ReadExpectation>>>;

/// Scripted [`LlmProvider`]: one item list per invocation, in order.
/// Exhaustion is a loud scripting error, not a silent decline: the call
/// fails, and [`ScriptedLlm::exhausted`] tells the runner. Records every
/// request for `expect_llm`. Also the FFI bindings' `{"provider":
/// "scripted"}` implementation.
pub struct ScriptedLlm {
    turns: Mutex<VecDeque<Vec<CompletionItem>>>,
    requests: Mutex<Vec<CompletionRequest>>,
    exhausted: AtomicBool,
}

impl ScriptedLlm {
    /// Builds a provider from scripted turns.
    #[must_use]
    pub fn new(turns: &[Vec<LlmItem>]) -> Self {
        let turns = turns
            .iter()
            .map(|items| items.iter().map(|item| item.clone().into()).collect())
            .collect();
        Self {
            turns: Mutex::new(turns),
            requests: Mutex::new(Vec::new()),
            exhausted: AtomicBool::new(false),
        }
    }

    /// Every request received so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().expect("llm requests lock").clone()
    }

    /// Whether the implementation asked for more turns than were scripted.
    #[must_use]
    pub fn exhausted(&self) -> bool {
        self.exhausted.load(Ordering::SeqCst)
    }

    /// The runner's checks on the model seam after a vector: the script
    /// was never exhausted, and `expect_llm` has one entry per invocation,
    /// each holding for its request. Turns left unconsumed are allowed: a
    /// vector may script a turn that a correct implementation never asks
    /// for (a session that ended, a request that fails first).
    ///
    /// # Errors
    ///
    /// A description of the first divergence.
    pub fn check(&self, expect: Option<&[LlmExpectation]>) -> Result<(), String> {
        let requests = self.requests();
        if self.exhausted() {
            return Err(format!(
                "llm script exhausted: the implementation made {} model call(s), \
                 the script has fewer turns",
                requests.len()
            ));
        }
        let Some(expect) = expect else {
            return Ok(());
        };
        if expect.len() != requests.len() {
            return Err(format!(
                "expect_llm: expected {} model invocation(s), got {}",
                expect.len(),
                requests.len()
            ));
        }
        for (index, (want, request)) in expect.iter().zip(&requests).enumerate() {
            want.check(request)
                .map_err(|err| format!("expect_llm[{index}]: {err}"))?;
        }
        Ok(())
    }
}

#[async_trait]
impl LlmProvider for ScriptedLlm {
    async fn complete(&self, request: CompletionRequest) -> Result<Vec<CompletionItem>, LlmError> {
        self.requests
            .lock()
            .expect("llm requests lock")
            .push(request);
        let turn = self.turns.lock().expect("llm script lock").pop_front();
        turn.ok_or_else(|| {
            self.exhausted.store(true, Ordering::SeqCst);
            LlmError::Provider(
                "scripted llm exhausted — the script has fewer turns than the \
                 implementation requests (scripting error)"
                    .to_owned(),
            )
        })
    }
}

struct ScriptedAuthz {
    script: AuthzScript,
    calls: AtomicUsize,
}

#[async_trait]
impl AuthzResolver<VectorPrincipal> for ScriptedAuthz {
    async fn authorize(
        &self,
        _principal: &VectorPrincipal,
        _action_id: &str,
        _params: &JsonMap,
    ) -> AuthzDecision {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let behavior = match &self.script {
            AuthzScript::Default { default } => default,
            AuthzScript::Sequence { sequence, then } => sequence.get(call).unwrap_or(then),
        };
        match behavior {
            AuthzBehavior::Allow => AuthzDecision::Allow,
            AuthzBehavior::Deny(reason) => AuthzDecision::Deny(reason.clone()),
        }
    }
}

struct ScriptedHandler {
    action_id: String,
    script: HandlerScript,
    log: ExecutionLog,
}

#[async_trait]
impl ActionHandler<VectorPrincipal> for ScriptedHandler {
    async fn execute(
        &self,
        params: &JsonMap,
        _principal: &VectorPrincipal,
    ) -> Result<Value, HandlerError> {
        self.log
            .lock()
            .expect("execution log lock")
            .push(ExecutionExpectation {
                action_id: self.action_id.clone(),
                params: params.clone(),
            });
        match &self.script {
            HandlerScript::Return(value) => Ok(value.clone()),
            HandlerScript::Fail(message) => Err(HandlerError::Rejected(message.clone())),
        }
    }
}

struct ScriptedDryRun {
    script: DryRunScript,
    calls: AtomicUsize,
}

#[async_trait]
impl DryRunHandler<VectorPrincipal> for ScriptedDryRun {
    async fn dry_run(
        &self,
        _params: &JsonMap,
        _principal: &VectorPrincipal,
    ) -> Result<DryRunPreview, HandlerError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let behavior = match &self.script {
            DryRunScript::One(behavior) => behavior,
            DryRunScript::Sequence { sequence, then } => sequence.get(call).unwrap_or(then),
        };
        match behavior {
            DryRunBehavior::Preview(preview) => Ok(preview.clone()),
            DryRunBehavior::Fail(message) => Err(HandlerError::Rejected(message.clone())),
        }
    }
}

struct ScriptedReader {
    view_id: String,
    script: ReadScript,
    calls: AtomicUsize,
    log: ReadLog,
}

#[async_trait]
impl ViewReader<VectorPrincipal> for ScriptedReader {
    async fn read(
        &self,
        params: &JsonMap,
        _principal: &VectorPrincipal,
    ) -> Result<Value, HandlerError> {
        self.log
            .lock()
            .expect("read log lock")
            .push(ReadExpectation {
                view_id: self.view_id.clone(),
                params: params.clone(),
            });
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let behavior = match &self.script {
            ReadScript::One(behavior) => behavior,
            ReadScript::Sequence { sequence, then } => sequence.get(call).unwrap_or(then),
        };
        match behavior {
            ReadBehavior::Return(data) => Ok(data.clone()),
            ReadBehavior::Fail(message) => Err(HandlerError::Rejected(message.clone())),
        }
    }
}

/// A runnable agent assembled from a fixture, with the logs and the model
/// script the runner checks afterwards.
pub struct ScriptedAgent {
    /// The agent under test.
    pub agent: Arc<Agent<VectorPrincipal>>,
    /// Handler invocations.
    pub executions: ExecutionLog,
    /// View-reader invocations.
    pub reads: ReadLog,
    /// The scripted model, with its recorded requests.
    pub llm: Arc<ScriptedLlm>,
}

/// Assembles a runnable agent from a fixture and a vector's seam scripts.
///
/// # Panics
///
/// On fixture-authoring errors (action or view without a script entry,
/// invalid registry) — loud failure is the point.
#[must_use]
pub fn build_agent(fixture: &Fixture, vector: &Vector) -> ScriptedAgent {
    let log: ExecutionLog = Arc::new(Mutex::new(Vec::new()));
    let reads: ReadLog = Arc::new(Mutex::new(Vec::new()));
    let mut builder = RegistryBuilder::from_schema(fixture.registry.clone());
    for def in &fixture.registry.views {
        let script = fixture.views.get(&def.id).unwrap_or_else(|| {
            panic!(
                "fixture `{}` has no view script for `{}`",
                fixture.name, def.id
            )
        });
        builder = builder.attach_reader(
            def.id.clone(),
            ScriptedReader {
                view_id: def.id.clone(),
                script: script.read.clone(),
                calls: AtomicUsize::new(0),
                log: Arc::clone(&reads),
            },
        );
    }
    if let Some(stray) = fixture
        .views
        .keys()
        .find(|id| !fixture.registry.views.iter().any(|def| &def.id == *id))
    {
        panic!(
            "fixture `{}` scripts `{stray}`, which is not a view of its registry",
            fixture.name
        );
    }
    for def in &fixture.registry.actions {
        let script = fixture
            .scripts
            .get(&def.id)
            .unwrap_or_else(|| panic!("fixture `{}` has no script for `{}`", fixture.name, def.id));
        builder = builder.attach(
            def.id.clone(),
            Arc::new(ScriptedHandler {
                action_id: def.id.clone(),
                script: script.handler.clone(),
                log: Arc::clone(&log),
            }),
            script.dry_run.clone().map(|dry_run| {
                Arc::new(ScriptedDryRun {
                    script: dry_run,
                    calls: AtomicUsize::new(0),
                }) as Arc<dyn DryRunHandler<VectorPrincipal>>
            }),
            script
                .slots
                .clone()
                .map(|slots| Arc::new(DeclarativeSlots(slots)) as Arc<dyn SlotBuilder>),
        );
    }
    let registry = builder.build().expect("fixture registry is valid");
    let llm = Arc::new(ScriptedLlm::new(&vector.llm));
    let agent = Agent::new(
        Arc::new(registry),
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        Arc::new(ScriptedAuthz {
            script: vector.authz.clone(),
            calls: AtomicUsize::new(0),
        }),
        Arc::new(
            fixture
                .registry
                .context_resolver()
                .expect("fixture registries map every context param"),
        ),
    );
    ScriptedAgent {
        agent: Arc::new(agent),
        executions: log,
        reads,
        llm,
    }
}
