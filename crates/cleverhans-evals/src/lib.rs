//! Eval harness (spec build order step 6). A case is an *utterance* or a
//! *suggestion request* in a context, and what should come of it:
//!
//! - `action`: the utterance resolves to this action with these params;
//! - `decline`: the utterance gets an answer and no proposal;
//! - `answer`: the utterance gets an answer, with no proposal, that
//!   contains (or does not contain) given text — a question about the
//!   views the context names (spec §4.4, §5);
//! - `suggestion`: a `RequestSuggestion` at a suggestion point (spec §4.5,
//!   §6.3) ends with this status, value and proposed actions.
//!
//! Cases run through the full agent pipeline — model selection, param fill,
//! validation — not just the raw provider, so a case passes only if a real
//! session would have produced the expected result. Registry
//! `description`s are the tuning surface (spec §4); run the same suite
//! against every provider/model you deploy, especially weaker local models
//! (spec §8).

use std::fmt;

use serde::Deserialize;

use cleverhans_core::JsonMap;
use cleverhans_core::agent::{Agent, Session};
use cleverhans_core::envelope::{ClientEvent, Context, ServerEvent, SuggestionStatus};

/// The `request_id` a suggestion case sends with its `RequestSuggestion`.
pub const REQUEST_ID: &str = "eval";

/// One eval case: an utterance or a suggestion request in a context, and
/// what should come of it.
///
/// A case file names exactly one of `utterance` and `suggestion_id`;
/// [`load_cases`] refuses a case with both or neither, and a case whose
/// `expected` kind does not fit its input.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawCase")]
pub struct EvalCase {
    /// Human-readable case name.
    pub name: String,
    /// What the user says. Empty for a suggestion case.
    pub utterance: String,
    /// The suggestion point to request instead of sending an utterance.
    /// When set, the case is a suggestion case and `utterance` is ignored.
    pub suggestion_id: Option<String>,
    /// The context snapshot the case runs in. For a question, its `views`
    /// name what the turn reads.
    pub context: Context,
    /// What the agent should do with it.
    pub expected: Expected,
}

/// A case as written in the file, before the input is checked.
#[derive(Deserialize)]
struct RawCase {
    name: String,
    #[serde(default)]
    utterance: Option<String>,
    #[serde(default)]
    suggestion_id: Option<String>,
    #[serde(default)]
    context: Context,
    expected: Expected,
}

impl TryFrom<RawCase> for EvalCase {
    type Error = String;

    fn try_from(raw: RawCase) -> Result<Self, Self::Error> {
        let RawCase {
            name,
            utterance,
            suggestion_id,
            context,
            expected,
        } = raw;
        let kind = expected.kind();
        let wants_suggestion = matches!(expected, Expected::Suggestion { .. });
        let utterance = match (utterance, &suggestion_id) {
            (Some(_), Some(_)) => {
                return Err(format!(
                    "case `{name}`: has both `utterance` and `suggestion_id`; give exactly one"
                ));
            }
            (None, None) => {
                return Err(format!(
                    "case `{name}`: has neither `utterance` nor `suggestion_id`; give exactly one"
                ));
            }
            (Some(_), None) if wants_suggestion => {
                return Err(format!(
                    "case `{name}`: expected kind `suggestion` needs a `suggestion_id`, \
                     not an `utterance`"
                ));
            }
            (None, Some(_)) if !wants_suggestion => {
                return Err(format!(
                    "case `{name}`: a `suggestion_id` case needs expected kind \
                     `suggestion`, not `{kind}`"
                ));
            }
            (utterance, _) => utterance.unwrap_or_default(),
        };
        Ok(Self {
            name,
            utterance,
            suggestion_id,
            context,
            expected,
        })
    }
}

/// The expected outcome of a case.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Expected {
    /// A proposal for this action, with at least these params (subset
    /// match — context-sourced params the case doesn't list are ignored).
    Action {
        /// The expected action ID.
        action_id: String,
        /// Params that must be present with exactly these values.
        #[serde(default)]
        params: JsonMap,
    },
    /// No proposal: the agent should answer conversationally (out-of-scope
    /// requests, ambiguity, chit-chat).
    Decline,
    /// No proposal and no error, and the answer text (the `done: true` chat
    /// messages of the turn, joined by newlines) contains every string of
    /// `contains` and none of `not_contains`, ignoring case.
    Answer {
        /// Text the answer must contain.
        #[serde(default)]
        contains: Vec<String>,
        /// Text the answer must not contain.
        #[serde(default)]
        not_contains: Vec<String>,
    },
    /// The `SuggestionResult` of a suggestion case.
    Suggestion {
        /// The status the result must have.
        status: SuggestionStatus,
        /// Checks on the result's value; the result must have a value.
        #[serde(default)]
        value: Option<ValueExpectation>,
        /// Action IDs that must be among those of the proposals the request
        /// produced (subset match — other proposals are allowed).
        #[serde(default)]
        action_ids: Vec<String>,
    },
}

/// Checks on a suggested value. All text checks ignore case. They apply to
/// the value itself when it is a JSON string, else to its compact JSON text.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ValueExpectation {
    /// Text the value must contain.
    #[serde(default)]
    pub contains: Vec<String>,
    /// Text the value must not contain.
    #[serde(default)]
    pub not_contains: Vec<String>,
    /// The most characters the value may have.
    #[serde(default)]
    pub max_length: Option<usize>,
}

impl ValueExpectation {
    /// Whether `value` passes every check.
    #[must_use]
    pub fn matches(&self, value: &serde_json::Value) -> bool {
        let text = value_text(value);
        text_matches(&text, &self.contains, &self.not_contains)
            && self
                .max_length
                .is_none_or(|max| text.chars().count() <= max)
    }
}

impl Expected {
    /// The `kind` tag of this expectation in a case file.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Action { .. } => "action",
            Self::Decline => "decline",
            Self::Answer { .. } => "answer",
            Self::Suggestion { .. } => "suggestion",
        }
    }

    /// Whether `actual` satisfies this expectation.
    #[must_use]
    pub fn matches(&self, actual: &Actual) -> bool {
        match (self, actual) {
            (Self::Decline, Actual::Answered { .. }) => true,
            (
                Self::Action { action_id, params },
                Actual::Proposed {
                    action_id: proposed,
                    params: filled,
                    ..
                },
            ) => {
                action_id == proposed
                    && params
                        .iter()
                        .all(|(key, value)| filled.get(key) == Some(value))
            }
            (
                Self::Answer {
                    contains,
                    not_contains,
                },
                Actual::Answered { answer },
            ) => text_matches(answer, contains, not_contains),
            (
                Self::Suggestion {
                    status,
                    value,
                    action_ids,
                },
                Actual::Suggestion {
                    status: got_status,
                    value: got_value,
                    action_ids: proposed,
                    ..
                },
            ) => {
                let value_ok = match (value, got_value) {
                    (None, _) => true,
                    (Some(expected), Some(got)) => expected.matches(got),
                    (Some(_), None) => false,
                };
                status == got_status
                    && value_ok
                    && action_ids.iter().all(|id| proposed.contains(id))
            }
            _ => false,
        }
    }
}

/// The text of a value that the value checks see.
fn value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Case-insensitive substring checks.
fn text_matches(text: &str, contains: &[String], not_contains: &[String]) -> bool {
    let text = text.to_lowercase();
    contains
        .iter()
        .all(|needle| text.contains(&needle.to_lowercase()))
        && !not_contains
            .iter()
            .any(|needle| text.contains(&needle.to_lowercase()))
}

/// `"a", "b"`.
fn quoted(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("\"{item}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn params_text(params: &JsonMap) -> String {
    serde_json::Value::Object(params.clone()).to_string()
}

/// One line per check, so a report can indent them.
impl fmt::Display for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Action { action_id, params } => {
                write!(f, "a proposal of {action_id}")?;
                if !params.is_empty() {
                    write!(f, "\nparams include: {}", params_text(params))?;
                }
                Ok(())
            }
            Self::Decline => f.write_str("a decline: an answer, no proposal"),
            Self::Answer {
                contains,
                not_contains,
            } => {
                f.write_str("an answer, no proposal")?;
                if !contains.is_empty() {
                    write!(f, "\ncontains: {}", quoted(contains))?;
                }
                if !not_contains.is_empty() {
                    write!(f, "\nnot contains: {}", quoted(not_contains))?;
                }
                Ok(())
            }
            Self::Suggestion {
                status,
                value,
                action_ids,
            } => {
                write!(f, "a suggestion with status {status}")?;
                if let Some(value) = value {
                    if value.contains.is_empty()
                        && value.not_contains.is_empty()
                        && value.max_length.is_none()
                    {
                        f.write_str("\nvalue: any")?;
                    }
                    if !value.contains.is_empty() {
                        write!(f, "\nvalue contains: {}", quoted(&value.contains))?;
                    }
                    if !value.not_contains.is_empty() {
                        write!(f, "\nvalue not contains: {}", quoted(&value.not_contains))?;
                    }
                    if let Some(max) = value.max_length {
                        write!(f, "\nvalue at most {max} characters")?;
                    }
                }
                if !action_ids.is_empty() {
                    write!(f, "\nproposals include: {}", action_ids.join(", "))?;
                }
                Ok(())
            }
        }
    }
}

/// What the agent actually did.
#[derive(Debug, Clone, PartialEq)]
pub enum Actual {
    /// Proposed this action with these (fully filled) params. The first
    /// proposal of the turn.
    Proposed {
        /// Proposed action ID.
        action_id: String,
        /// Filled params from the proposal.
        params: JsonMap,
        /// The prose of the turn, if any (see [`Actual::Answered`]).
        answer: String,
    },
    /// Answered without a proposal and without an error.
    Answered {
        /// The text of the turn's `done: true` chat messages, joined by
        /// newlines.
        answer: String,
    },
    /// The turn produced a stream error (provider failure etc.), or a
    /// suggestion request ended without a `SuggestionResult`.
    Error(String),
    /// The `SuggestionResult` of a suggestion request.
    Suggestion {
        /// The result's status.
        status: SuggestionStatus,
        /// The suggested value, at a value point.
        value: Option<serde_json::Value>,
        /// The action IDs of the proposals the request produced, in order.
        action_ids: Vec<String>,
        /// The result's note.
        note: Option<String>,
    },
}

/// One line per fact, so a report can indent them.
impl fmt::Display for Actual {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Proposed {
                action_id,
                params,
                answer,
            } => {
                write!(f, "a proposal of {action_id}")?;
                write!(f, "\nparams: {}", params_text(params))?;
                if !answer.is_empty() {
                    write!(f, "\nanswer: \"{answer}\"")?;
                }
                Ok(())
            }
            Self::Answered { answer } => {
                f.write_str("an answer, no proposal")?;
                if answer.is_empty() {
                    f.write_str("\nanswer: (empty)")
                } else {
                    write!(f, "\nanswer: \"{answer}\"")
                }
            }
            Self::Error(message) => write!(f, "an error: {message}"),
            Self::Suggestion {
                status,
                value,
                action_ids,
                note,
            } => {
                write!(f, "a suggestion with status {status}")?;
                match value {
                    Some(serde_json::Value::String(text)) => write!(
                        f,
                        "\nvalue: \"{text}\" ({} characters)",
                        text.chars().count()
                    )?,
                    Some(other) => write!(f, "\nvalue: {other}")?,
                    None => f.write_str("\nvalue: no value")?,
                }
                if action_ids.is_empty() {
                    f.write_str("\nproposed action IDs: none")?;
                } else {
                    write!(f, "\nproposed action IDs: {}", action_ids.join(", "))?;
                }
                match note {
                    Some(note) => write!(f, "\nnote: \"{note}\""),
                    None => f.write_str("\nnote: none"),
                }
            }
        }
    }
}

/// One case's result.
#[derive(Debug, Clone)]
pub struct EvalOutcome {
    /// The case that ran.
    pub case: EvalCase,
    /// What happened.
    pub actual: Actual,
    /// Whether `actual` satisfies `case.expected`.
    pub passed: bool,
}

/// A whole suite's results.
#[derive(Debug)]
pub struct EvalReport {
    /// Per-case outcomes, in input order.
    pub outcomes: Vec<EvalOutcome>,
}

impl EvalReport {
    /// Passed / total.
    #[must_use]
    pub fn passed(&self) -> usize {
        self.outcomes.iter().filter(|o| o.passed).count()
    }

    /// Fraction of cases passed, 0.0–1.0 (1.0 for an empty suite).
    #[must_use]
    pub fn accuracy(&self) -> f64 {
        if self.outcomes.is_empty() {
            return 1.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "eval suites are far below 2^52 cases"
        )]
        {
            self.passed() as f64 / self.outcomes.len() as f64
        }
    }

    /// Whether every case passed.
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.passed() == self.outcomes.len()
    }
}

/// Writes `label` and the first line of `body`, then the other lines of
/// `body` indented under the first.
fn write_block(f: &mut fmt::Formatter<'_>, label: &str, body: &dyn fmt::Display) -> fmt::Result {
    const INDENT: &str = "       ";
    let text = body.to_string();
    let mut lines = text.split('\n');
    writeln!(f, "{INDENT}{label}{}", lines.next().unwrap_or_default())?;
    let pad = " ".repeat(label.len());
    for line in lines {
        writeln!(f, "{INDENT}{pad}{line}")?;
    }
    Ok(())
}

impl fmt::Display for EvalReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for outcome in &self.outcomes {
            let mark = if outcome.passed { "PASS" } else { "FAIL" };
            writeln!(f, "[{mark}] {}", outcome.case.name)?;
            if !outcome.passed {
                write_block(f, "expected: ", &outcome.case.expected)?;
                write_block(f, "actual:   ", &outcome.actual)?;
            }
        }
        writeln!(
            f,
            "{}/{} passed ({:.0}%)",
            self.passed(),
            self.outcomes.len(),
            self.accuracy() * 100.0
        )
    }
}

/// Parses a JSON array of [`EvalCase`]s.
///
/// # Errors
///
/// The underlying serde error for malformed case files, and a message
/// naming the case when a case has both or neither of `utterance` and
/// `suggestion_id`, or an `expected` kind that does not fit its input.
pub fn load_cases(json: &str) -> Result<Vec<EvalCase>, serde_json::Error> {
    serde_json::from_str(json)
}

/// Runs one case in a fresh session.
pub async fn run_case<P: Clone + Send + Sync>(
    agent: &Agent<P>,
    principal: &P,
    case: EvalCase,
) -> EvalOutcome {
    let mut session = Session::new(principal.clone());
    agent
        .handle(
            &mut session,
            ClientEvent::Init {
                spec_version: cleverhans_core::SPEC_VERSION.to_owned(),
                context: case.context.clone(),
            },
        )
        .await;
    let actual = if let Some(suggestion_id) = &case.suggestion_id {
        let events = agent
            .handle(
                &mut session,
                ClientEvent::RequestSuggestion {
                    suggestion_id: suggestion_id.clone(),
                    request_id: REQUEST_ID.to_owned(),
                },
            )
            .await;
        suggestion_actual(events)
    } else {
        let events = agent
            .handle(
                &mut session,
                ClientEvent::UserMessage {
                    text: case.utterance.clone(),
                    client_msg_id: REQUEST_ID.to_owned(),
                },
            )
            .await;
        turn_actual(events)
    };
    let passed = case.expected.matches(&actual);
    EvalOutcome {
        case,
        actual,
        passed,
    }
}

/// What a chat turn came to: its first proposal or error, else its answer.
fn turn_actual(events: Vec<ServerEvent>) -> Actual {
    let mut segments: Vec<String> = Vec::new();
    let mut proposal: Option<(String, JsonMap)> = None;
    let mut error: Option<String> = None;
    for event in events {
        match event {
            ServerEvent::ChatMessage {
                text, done: true, ..
            } => segments.push(text),
            ServerEvent::ActionProposal(found) if proposal.is_none() && error.is_none() => {
                proposal = Some((found.action_id, found.params));
            }
            ServerEvent::Error { message, .. } if proposal.is_none() && error.is_none() => {
                error = Some(message);
            }
            _ => {}
        }
    }
    let answer = segments.join("\n");
    match (proposal, error) {
        (Some((action_id, params)), _) => Actual::Proposed {
            action_id,
            params,
            answer,
        },
        (None, Some(message)) => Actual::Error(message),
        (None, None) => Actual::Answered { answer },
    }
}

/// What a suggestion request came to: its `SuggestionResult` with the
/// action IDs of the proposals before it.
fn suggestion_actual(events: Vec<ServerEvent>) -> Actual {
    let mut action_ids = Vec::new();
    let mut error = None;
    for event in events {
        match event {
            ServerEvent::ActionProposal(proposal) => action_ids.push(proposal.action_id),
            ServerEvent::Error { message, .. } => {
                error.get_or_insert(message);
            }
            ServerEvent::SuggestionResult {
                status,
                value,
                note,
                ..
            } => {
                return Actual::Suggestion {
                    status,
                    value,
                    action_ids,
                    note,
                };
            }
            _ => {}
        }
    }
    Actual::Error(
        error.unwrap_or_else(|| "the request ended without a suggestion_result".to_owned()),
    )
}

/// Runs every case, each in its own fresh session.
pub async fn run_suite<P: Clone + Send + Sync>(
    agent: &Agent<P>,
    principal: &P,
    cases: Vec<EvalCase>,
) -> EvalReport {
    let mut outcomes = Vec::with_capacity(cases.len());
    for case in cases {
        outcomes.push(run_case(agent, principal, case).await);
    }
    EvalReport { outcomes }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use serde_json::json;

    use cleverhans_core::error::{HandlerError, LlmError};
    use cleverhans_core::registry::{
        ActionDef, BlockDef, ParamSource, ParamSpec, Registry, SuggestionDef, ValueType, ViewDef,
    };
    use cleverhans_core::seams::{
        ActionHandler, AuthzDecision, AuthzResolver, CompletionItem, CompletionRequest,
        ContextParamResolver, LlmProvider,
    };
    use cleverhans_core::test_util::ScriptedLlm;

    use super::*;

    #[derive(Clone)]
    struct User;

    /// Fake "model" that proposes `note.create` when the utterance mentions
    /// a note, and chats otherwise — enough to exercise the harness itself.
    struct KeywordLlm;

    #[async_trait]
    impl LlmProvider for KeywordLlm {
        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> Result<Vec<CompletionItem>, LlmError> {
            let utterance = &request
                .messages
                .iter()
                .rev()
                .find(|turn| turn.role == cleverhans_core::seams::ChatRole::User)
                .expect("a user turn")
                .content;
            if utterance.contains("note") {
                let mut arguments = JsonMap::new();
                arguments.insert("text".to_owned(), json!("buy milk"));
                Ok(vec![CompletionItem::ToolCall {
                    name: "note.create".to_owned(),
                    arguments,
                }])
            } else {
                Ok(vec![CompletionItem::Text(
                    "Can't help with that.".to_owned(),
                )])
            }
        }
    }

    struct OkHandler;

    #[async_trait]
    impl ActionHandler<User> for OkHandler {
        async fn execute(
            &self,
            _params: &JsonMap,
            _principal: &User,
        ) -> Result<serde_json::Value, HandlerError> {
            Ok(serde_json::Value::Null)
        }
    }

    struct AllowAll;

    #[async_trait]
    impl AuthzResolver<User> for AllowAll {
        async fn authorize(
            &self,
            _principal: &User,
            _action_id: &str,
            _params: &JsonMap,
        ) -> AuthzDecision {
            AuthzDecision::Allow
        }
    }

    struct NoContextParams;

    impl ContextParamResolver for NoContextParams {
        fn resolve(
            &self,
            _action_id: &str,
            _param: &ParamSpec,
            _context: &Context,
        ) -> Option<serde_json::Value> {
            None
        }
    }

    fn action(id: &str, description: &str, params: Vec<ParamSpec>) -> ActionDef {
        ActionDef {
            id: id.to_owned(),
            description: description.to_owned(),
            params,
            block_type: "confirm".to_owned(),
            mutates: false,
            authz_key: id.to_owned(),
            display: None,
        }
    }

    /// Notes: two actions, one view of the open note, a value point and an
    /// action point.
    fn registry() -> Registry<User> {
        Registry::builder()
            .block(BlockDef {
                block_type: "confirm".to_owned(),
                slots: vec![],
            })
            .action(
                action(
                    "note.create",
                    "Create a note",
                    vec![ParamSpec {
                        name: "text".to_owned(),
                        description: "Note body".to_owned(),
                        ty: ValueType::String,
                        source: ParamSource::Utterance,
                        required: true,
                    }],
                ),
                Arc::new(OkHandler),
                None,
                None,
            )
            .action(
                action("note.pin", "Pin the open note", vec![]),
                Arc::new(OkHandler),
                None,
                None,
            )
            .view(
                ViewDef {
                    id: "note.open".to_owned(),
                    description: "The open note: title and word count".to_owned(),
                    params: vec![],
                    authz_key: "note.open".to_owned(),
                },
                |_: JsonMap, _: User| async {
                    Ok(json!({ "title": "Weekly notes", "words": 120 }))
                },
            )
            .suggestion(SuggestionDef {
                id: "note.title.suggest".to_owned(),
                description: "Suggest a short title for the open note".to_owned(),
                views: vec!["note.open".to_owned()],
                value: Some(ValueType::String),
                actions: None,
            })
            .suggestion(SuggestionDef {
                id: "note.tidy.suggest".to_owned(),
                description: "Suggest what to do with the open note".to_owned(),
                views: vec!["note.open".to_owned()],
                value: None,
                actions: Some(vec!["note.create".to_owned(), "note.pin".to_owned()]),
            })
            .build()
            .expect("valid registry")
    }

    fn agent_with(llm: Arc<dyn LlmProvider>) -> Agent<User> {
        Agent::new(
            Arc::new(registry()),
            llm,
            Arc::new(AllowAll),
            Arc::new(NoContextParams),
        )
    }

    fn agent() -> Agent<User> {
        agent_with(Arc::new(KeywordLlm))
    }

    /// An agent whose model answers each completion from `turns`, in order.
    fn scripted(turns: Vec<Vec<CompletionItem>>) -> (Agent<User>, Arc<ScriptedLlm>) {
        let llm = Arc::new(ScriptedLlm::new(turns));
        (agent_with(llm.clone()), llm)
    }

    fn text(content: &str) -> Vec<CompletionItem> {
        vec![CompletionItem::Text(content.to_owned())]
    }

    fn call(name: &str, arguments: serde_json::Value) -> CompletionItem {
        let serde_json::Value::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        CompletionItem::ToolCall {
            name: name.to_owned(),
            arguments,
        }
    }

    async fn run(turns: Vec<Vec<CompletionItem>>, cases: &str) -> EvalReport {
        let (agent, _llm) = scripted(turns);
        let cases = load_cases(cases).expect("valid cases");
        run_suite(&agent, &User, cases).await
    }

    fn passes(report: &EvalReport) -> Vec<bool> {
        report.outcomes.iter().map(|o| o.passed).collect()
    }

    fn load_error(cases: &str) -> String {
        load_cases(cases)
            .expect_err("the case file must not load")
            .to_string()
    }

    fn cases_json() -> &'static str {
        r#"[
            {
                "name": "note request maps to note.create with the body",
                "utterance": "note: buy milk",
                "expected": {"kind": "action", "action_id": "note.create",
                             "params": {"text": "buy milk"}}
            },
            {
                "name": "chit-chat declines",
                "utterance": "how are you?",
                "expected": {"kind": "decline"}
            },
            {
                "name": "wrong expectation fails",
                "utterance": "note: buy milk",
                "expected": {"kind": "decline"}
            }
        ]"#
    }

    #[tokio::test]
    async fn suite_scores_matches_and_mismatches() {
        let agent = agent();
        let cases = load_cases(cases_json()).expect("valid cases");

        let report = run_suite(&agent, &User, cases).await;

        assert_eq!(
            passes(&report),
            vec![true, true, false],
            "report:\n{report}"
        );
        assert_eq!(report.passed(), 2);
    }

    #[tokio::test]
    async fn param_subset_match_ignores_extra_filled_params() {
        let agent = agent();
        let case = EvalCase {
            name: "params ignored when not listed".to_owned(),
            utterance: "note: buy milk".to_owned(),
            suggestion_id: None,
            context: Context::default(),
            expected: Expected::Action {
                action_id: "note.create".to_owned(),
                params: JsonMap::new(),
            },
        };

        let outcome = run_case(&agent, &User, case).await;

        assert!(outcome.passed, "got {}", outcome.actual);
    }

    #[test]
    fn old_case_files_still_load_with_the_same_meaning() {
        // Two cases of crates/cleverhans-demo/eval-cases.json and one of the
        // create-cleverhans template, as they were before answer and
        // suggestion cases existed.
        let cases = load_cases(
            r#"[
              {
                "name": "rename with explicit title",
                "utterance": "rename this document to Q3 Roadmap",
                "context": { "route": "/documents/doc-1", "selected_record_id": "doc-1", "view_type": "detail" },
                "expected": { "kind": "action", "action_id": "document.rename",
                              "params": { "title": "Q3 Roadmap", "documentId": "doc-1" } }
              },
              {
                "name": "out-of-scope request declines",
                "utterance": "what's the weather in Oslo?",
                "context": { "route": "/documents/doc-1", "selected_record_id": "doc-1" },
                "expected": { "kind": "decline" }
              },
              {
                "name": "nothing selected declines",
                "utterance": "archive this",
                "context": { "route": "/records", "selected_record_id": null, "view_type": "list" },
                "expected": { "kind": "decline" }
              }
            ]"#,
        )
        .expect("old case files load");

        assert_eq!(cases.len(), 3);
        assert!(cases.iter().all(|case| case.suggestion_id.is_none()));
        assert_eq!(cases[0].utterance, "rename this document to Q3 Roadmap");
        assert_eq!(
            cases[0].context.selected_record_id.as_deref(),
            Some("doc-1")
        );
        let Expected::Action { action_id, params } = &cases[0].expected else {
            panic!("expected an action, got {}", cases[0].expected);
        };
        assert_eq!(action_id, "document.rename");
        assert_eq!(params.get("title"), Some(&json!("Q3 Roadmap")));
        assert!(matches!(cases[1].expected, Expected::Decline));
        assert!(matches!(cases[2].expected, Expected::Decline));
        assert_eq!(cases[2].context.selected_record_id, None);
    }

    #[tokio::test]
    async fn an_answer_case_passes_when_the_answer_has_the_expected_text() {
        let (agent, llm) = scripted(vec![text("The note Weekly Notes has 120 words.")]);
        let cases = load_cases(
            r#"[{
                "name": "question about the open note",
                "utterance": "how long is this note?",
                "context": { "route": "/notes/n-1", "views": ["note.open"] },
                "expected": { "kind": "answer", "contains": ["weekly notes", "120"],
                              "not_contains": ["error"] }
            }]"#,
        )
        .expect("valid cases");

        let report = run_suite(&agent, &User, cases).await;

        assert_eq!(passes(&report), vec![true], "report:\n{report}");
        assert_eq!(
            report.outcomes[0].actual,
            Actual::Answered {
                answer: "The note Weekly Notes has 120 words.".to_owned()
            }
        );
        let requests = llm.requests();
        assert!(
            requests[0]
                .messages
                .iter()
                .any(|turn| turn.content.contains("Weekly notes")),
            "the turn reads the view the context names"
        );
    }

    #[tokio::test]
    async fn an_answer_case_fails_on_missing_or_forbidden_text() {
        let report = run(
            vec![
                text("The note has 120 words."),
                text("The note has 120 words."),
            ],
            r#"[
                { "name": "missing text", "utterance": "how long?",
                  "expected": { "kind": "answer", "contains": ["120", "200"] } },
                { "name": "forbidden text", "utterance": "how long?",
                  "expected": { "kind": "answer", "not_contains": ["WORDS"] } }
            ]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![false, false], "report:\n{report}");
    }

    #[tokio::test]
    async fn an_answer_case_fails_when_the_turn_proposes() {
        let report = run(
            vec![vec![call("note.create", json!({ "text": "buy milk" }))]],
            r#"[{ "name": "a question gets no proposal", "utterance": "note this",
                  "expected": { "kind": "answer" } }]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![false], "report:\n{report}");
        assert!(matches!(
            &report.outcomes[0].actual,
            Actual::Proposed { action_id, .. } if action_id == "note.create"
        ));
    }

    #[tokio::test]
    async fn a_value_suggestion_passes_its_checks() {
        let report = run(
            vec![vec![call(
                "note.title.suggest",
                json!({ "value": "Weekly review" }),
            )]],
            r#"[{
                "name": "title suggestion",
                "suggestion_id": "note.title.suggest",
                "context": { "route": "/notes/n-1" },
                "expected": { "kind": "suggestion", "status": "suggested",
                              "value": { "contains": ["WEEKLY"], "not_contains": ["monthly"],
                                         "max_length": 13 } }
            }]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![true], "report:\n{report}");
        assert_eq!(
            report.outcomes[0].actual,
            Actual::Suggestion {
                status: SuggestionStatus::Suggested,
                value: Some(json!("Weekly review")),
                action_ids: vec![],
                note: None,
            }
        );
    }

    #[tokio::test]
    async fn a_value_suggestion_fails_on_max_length_or_forbidden_text() {
        let title = || {
            vec![call(
                "note.title.suggest",
                json!({ "value": "Weekly review" }),
            )]
        };
        let report = run(
            vec![title(), title()],
            r#"[
                { "name": "too long", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "suggested",
                                "value": { "max_length": 12 } } },
                { "name": "forbidden text", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "suggested",
                                "value": { "not_contains": ["Review"] } } }
            ]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![false, false], "report:\n{report}");
    }

    #[tokio::test]
    async fn a_value_expectation_fails_when_there_is_no_value() {
        let report = run(
            vec![text("Nothing to suggest."), text("Nothing to suggest.")],
            r#"[
                { "name": "none without value checks", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "none" } },
                { "name": "none with a value check", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "none", "value": {} } }
            ]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![true, false], "report:\n{report}");
    }

    #[tokio::test]
    async fn an_action_suggestion_checks_a_subset_of_the_proposed_actions() {
        let both = || {
            vec![
                call("note.create", json!({ "text": "follow up" })),
                call("note.pin", json!({})),
            ]
        };
        let report = run(
            vec![both(), both()],
            r#"[
                { "name": "pin among the proposals", "suggestion_id": "note.tidy.suggest",
                  "expected": { "kind": "suggestion", "status": "suggested",
                                "action_ids": ["note.pin"] } },
                { "name": "an action that was not proposed", "suggestion_id": "note.tidy.suggest",
                  "expected": { "kind": "suggestion", "status": "suggested",
                                "action_ids": ["note.pin", "note.archive"] } }
            ]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![true, false], "report:\n{report}");
        let Actual::Suggestion { action_ids, .. } = &report.outcomes[0].actual else {
            panic!("expected a suggestion, got {}", report.outcomes[0].actual);
        };
        assert_eq!(action_ids, &["note.create", "note.pin"]);
    }

    #[tokio::test]
    async fn a_suggestion_case_fails_on_a_status_mismatch() {
        let report = run(
            vec![text("Nothing to suggest.")],
            r#"[
                { "name": "expected a value", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "suggested" } },
                { "name": "unregistered point fails", "suggestion_id": "note.unknown",
                  "expected": { "kind": "suggestion", "status": "failed" } }
            ]"#,
        )
        .await;

        assert_eq!(passes(&report), vec![false, true], "report:\n{report}");
    }

    #[test]
    fn a_case_needs_exactly_one_of_utterance_and_suggestion_id() {
        let both = load_error(
            r#"[{ "name": "both inputs", "utterance": "hi", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "none" } }]"#,
        );
        assert!(both.contains("case `both inputs`"), "{both}");
        assert!(
            both.contains("both `utterance` and `suggestion_id`"),
            "{both}"
        );

        let neither = load_error(r#"[{ "name": "no input", "expected": { "kind": "decline" } }]"#);
        assert!(neither.contains("case `no input`"), "{neither}");
        assert!(neither.contains("neither"), "{neither}");
    }

    #[test]
    fn an_expected_kind_must_fit_the_input() {
        let decline = load_error(
            r#"[{ "name": "declined suggestion", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "decline" } }]"#,
        );
        assert!(decline.contains("case `declined suggestion`"), "{decline}");
        assert!(decline.contains("not `decline`"), "{decline}");

        let action = load_error(
            r#"[{ "name": "action suggestion", "suggestion_id": "note.tidy.suggest",
                  "expected": { "kind": "action", "action_id": "note.pin" } }]"#,
        );
        assert!(action.contains("case `action suggestion`"), "{action}");

        let suggestion = load_error(
            r#"[{ "name": "suggested utterance", "utterance": "suggest a title",
                  "expected": { "kind": "suggestion", "status": "suggested" } }]"#,
        );
        assert!(
            suggestion.contains("case `suggested utterance`"),
            "{suggestion}"
        );
        assert!(
            suggestion.contains("needs a `suggestion_id`"),
            "{suggestion}"
        );
    }

    #[tokio::test]
    async fn the_report_of_a_failed_case_shows_expected_and_actual() {
        let report = run(
            vec![
                text("The note has 120 words."),
                vec![
                    CompletionItem::Text("I can note that.".to_owned()),
                    call("note.create", json!({ "text": "buy milk" })),
                ],
                text("Nothing fits this note."),
            ],
            r#"[
                { "name": "answer with the wrong count", "utterance": "how long?",
                  "expected": { "kind": "answer", "contains": ["200 words"],
                                "not_contains": ["error"] } },
                { "name": "decline that proposed", "utterance": "note: buy milk",
                  "expected": { "kind": "decline" } },
                { "name": "title expected", "suggestion_id": "note.title.suggest",
                  "expected": { "kind": "suggestion", "status": "suggested",
                                "value": { "contains": ["weekly"] } } }
            ]"#,
        )
        .await;
        let text = report.to_string();

        assert_eq!(passes(&report), vec![false, false, false], "{text}");
        for wanted in [
            "[FAIL] answer with the wrong count",
            "expected: an answer, no proposal",
            "contains: \"200 words\"",
            "not contains: \"error\"",
            "answer: \"The note has 120 words.\"",
            "[FAIL] decline that proposed",
            "a proposal of note.create",
            "answer: \"I can note that.\"",
            "expected: a suggestion with status suggested",
            "value contains: \"weekly\"",
            "actual:   a suggestion with status none",
            "value: no value",
            "proposed action IDs: none",
            "note: \"Nothing fits this note.\"",
            "0/3 passed (0%)",
        ] {
            assert!(text.contains(wanted), "missing {wanted:?} in:\n{text}");
        }
        assert!(!text.contains("Answered {"), "no debug dumps:\n{text}");
    }
}
