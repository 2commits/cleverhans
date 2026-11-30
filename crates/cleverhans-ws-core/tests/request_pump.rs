//! The pump as a request-shaped binding drives it (the HTTP + NDJSON
//! binding, spec §11): one message per call, the opening message apart, and
//! a fresh principal before each message.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};

use cleverhans_core::JsonMap;
use cleverhans_core::agent::Agent;
use cleverhans_core::envelope::Context;
use cleverhans_core::error::{HandlerError, LlmError};
use cleverhans_core::registry::{ActionDef, BlockDef, ParamSource, ParamSpec, Registry, ValueType};
use cleverhans_core::seams::{
    ActionHandler, AuthzDecision, AuthzResolver, CompletionItem, CompletionRequest,
    ContextParamResolver, LlmProvider,
};
use cleverhans_ws_core::{FrameOutcome, FramePump};

/// A principal whose permission can change between requests.
#[derive(Clone, Debug, PartialEq)]
struct User {
    id: &'static str,
    may_archive: bool,
}

struct ScriptedLlm(Mutex<VecDeque<Vec<CompletionItem>>>);

#[async_trait]
impl LlmProvider for ScriptedLlm {
    async fn complete(&self, _request: CompletionRequest) -> Result<Vec<CompletionItem>, LlmError> {
        self.0
            .lock()
            .expect("lock")
            .pop_front()
            .ok_or_else(|| LlmError::Provider("script exhausted".to_owned()))
    }
}

struct Archive;

#[async_trait]
impl ActionHandler<User> for Archive {
    async fn execute(&self, _params: &JsonMap, _principal: &User) -> Result<Value, HandlerError> {
        Ok(json!({"archived": true}))
    }
}

/// Allows the action exactly when the principal it is given may archive.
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

fn agent() -> Agent<User> {
    let registry = Registry::builder()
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
        .expect("valid registry");
    let llm = ScriptedLlm(Mutex::new(VecDeque::from([vec![
        CompletionItem::ToolCall {
            name: "record.archive".to_owned(),
            arguments: JsonMap::new(),
        },
    ]])));
    Agent::new(
        Arc::new(registry),
        Arc::new(llm),
        Arc::new(ByPermission),
        Arc::new(Selection),
    )
}

fn init() -> String {
    json!({
        "type": "init",
        "spec_version": "0.1.0-draft",
        "context": {"route": "/records/r-1", "selected_record_id": "r-1"},
    })
    .to_string()
}

/// Runs one message through the pump and returns what it answered.
async fn answer(
    pump: &mut FramePump<User>,
    agent: &Agent<User>,
    opening: bool,
    frame: &str,
) -> (Vec<Value>, FrameOutcome) {
    let mut out: Vec<String> = Vec::new();
    let mut collect = |json: String| {
        out.push(json);
        true
    };
    let outcome = if opening {
        pump.handle_opening_frame(agent, frame.as_bytes(), &mut collect)
            .await
    } else {
        pump.handle_bytes(agent, frame.as_bytes(), &mut collect)
            .await
    };
    let events = out
        .iter()
        .map(|json| serde_json::from_str(json).expect("JSON"))
        .collect();
    (events, outcome)
}

const ALEX: User = User {
    id: "alex",
    may_archive: true,
};

#[tokio::test]
async fn an_opening_init_opens_the_session_without_an_answer() {
    let agent = agent();
    let mut pump = FramePump::new(ALEX);

    let (events, outcome) = answer(&mut pump, &agent, true, &init()).await;

    assert_eq!(events, Vec::<Value>::new());
    assert_eq!(outcome, FrameOutcome::Continue);
    assert!(pump.is_initialized() && !pump.is_closed());
}

#[tokio::test]
async fn an_opening_message_of_an_unknown_type_is_answered_with_init_required() {
    let agent = agent();
    let mut pump = FramePump::new(ALEX);

    let (events, outcome) = answer(&mut pump, &agent, true, r#"{"type":"frobnicate"}"#).await;

    assert_eq!(
        events,
        vec![json!({
            "type": "error",
            "code": "init_required",
            "message": "first message on a stream must be `init` (spec §6.1)",
            "recoverable": false,
        })]
    );
    assert!(matches!(outcome, FrameOutcome::Closed(end) if end.code() == "init_required"));
}

#[tokio::test]
async fn a_malformed_opening_message_is_answered_and_opens_nothing() {
    let agent = agent();
    let mut pump = FramePump::new(ALEX);

    let (events, outcome) = answer(&mut pump, &agent, true, "not json").await;

    assert_eq!(
        events
            .iter()
            .map(|e| (e["code"].as_str(), e["recoverable"].as_bool()))
            .collect::<Vec<_>>(),
        vec![(Some("malformed_event"), Some(true))]
    );
    assert_eq!(outcome, FrameOutcome::Continue);
    assert!(!pump.is_initialized() && !pump.is_closed());
}

#[tokio::test]
async fn a_message_of_an_unknown_type_after_the_opening_is_ignored() {
    let agent = agent();
    let mut pump = FramePump::new(ALEX);
    answer(&mut pump, &agent, true, &init()).await;

    let (events, outcome) = answer(&mut pump, &agent, false, r#"{"type":"frobnicate"}"#).await;

    assert_eq!(events, Vec::<Value>::new());
    assert_eq!(outcome, FrameOutcome::Continue);
}

#[tokio::test]
async fn a_replaced_principal_decides_the_next_message() {
    let agent = agent();
    let mut pump = FramePump::new(ALEX);
    answer(&mut pump, &agent, true, &init()).await;
    let message = json!({"type": "user_message", "text": "archive it", "client_msg_id": "c-1"});
    let (proposed, _) = answer(&mut pump, &agent, false, &message.to_string()).await;
    assert_eq!(
        proposed[0]["type"],
        json!("action_proposal"),
        "{proposed:?}"
    );

    // The same user, whose permission was withdrawn since the proposal.
    let previous = pump.replace_principal(User {
        id: "alex",
        may_archive: false,
    });
    let confirm = json!({"type": "confirm_action", "proposal_id": proposed[0]["proposal_id"]});
    let (confirmed, _) = answer(&mut pump, &agent, false, &confirm.to_string()).await;

    assert_eq!(previous, ALEX);
    assert_eq!(
        (
            confirmed[0]["type"].as_str(),
            confirmed[0]["state"].as_str()
        ),
        (Some("proposal_state_changed"), Some("expired")),
        "confirm-time revalidation must see the new principal: {confirmed:?}"
    );
}
