//! The transport-agnostic envelope (spec §6).
//!
//! These types define message *shapes* only — never actions. `action_id` is a
//! plain string and `params`/`slots` are generic JSON maps, which is what
//! lets the envelope stay stable while the registry evolves freely.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::JsonMap;
use crate::proposal::ProposalState;

/// A context snapshot, app → agent (spec §6.2). Context flows one way and is
/// the only channel through which context-sourced params are filled.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// Current app route/location.
    pub route: String,
    /// Route or view parameters.
    #[serde(default)]
    pub params: JsonMap,
    /// Current selection, if any.
    #[serde(default)]
    pub selected_record_id: Option<String>,
    /// View kind, e.g. `"detail"` or `"list"`.
    #[serde(default)]
    pub view_type: Option<String>,
    /// App-defined additions.
    #[serde(default)]
    pub extensions: JsonMap,
    /// IDs of the registered views (spec §4.4) a `UserMessage` turn reads,
    /// in order. Naming a view grants nothing: an ID that is not a
    /// registered view is not read, and a registered one is read under the
    /// checks of spec §4.4.
    #[serde(default)]
    pub views: Vec<String>,
}

/// Messages from the app frontend to the agent (spec §6.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientEvent {
    /// Opens the session; must be the first message on a stream.
    Init {
        /// Protocol version the client speaks (§13).
        spec_version: String,
        /// Initial context snapshot.
        context: Context,
    },
    /// Replaces the current context snapshot.
    ContextUpdate {
        /// The new snapshot.
        context: Context,
        /// Client-monotonic sequence number; proposals record the snapshot
        /// they were built against. Must be greater than the last one the
        /// session applied (`Init`'s snapshot is 0), or the update is not
        /// applied and the agent answers `Error` `stale_context`.
        context_seq: u64,
    },
    /// A user chat turn.
    UserMessage {
        /// The utterance.
        text: String,
        /// Client-side correlation ID.
        client_msg_id: String,
    },
    /// The user confirms a proposal — triggers confirm-time revalidation and
    /// execution (spec §7.3).
    ConfirmAction {
        /// The proposal being confirmed.
        proposal_id: String,
    },
    /// The user declines a proposal. Terminal for that proposal.
    RejectAction {
        /// The proposal being rejected.
        proposal_id: String,
        /// Optional reason, fed back to the model as conversation context.
        #[serde(default)]
        reason: Option<String>,
    },
    /// Asks for a suggestion at a registered suggestion point (spec §4.5),
    /// without a user utterance. Answered with exactly one
    /// [`ServerEvent::SuggestionResult`], the last message the request
    /// produces.
    RequestSuggestion {
        /// The registered suggestion point.
        suggestion_id: String,
        /// Client-generated, unique within the session; echoed on the result
        /// and on every proposal the request produces.
        request_id: String,
    },
}

impl ClientEvent {
    /// Every wire tag this version of the envelope knows, one per variant.
    /// A receiver ignores a message whose `type` is not among them
    /// (spec §13).
    pub const KINDS: [&'static str; 6] = [
        "init",
        "context_update",
        "user_message",
        "confirm_action",
        "reject_action",
        "request_suggestion",
    ];

    /// The wire tag of this event, for logging and metrics.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Init { .. } => "init",
            Self::ContextUpdate { .. } => "context_update",
            Self::UserMessage { .. } => "user_message",
            Self::ConfirmAction { .. } => "confirm_action",
            Self::RejectAction { .. } => "reject_action",
            Self::RequestSuggestion { .. } => "request_suggestion",
        }
    }
}

/// Permission-correct preview of what a mutating action would do (spec §6.4).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DryRunPreview {
    /// How many records the action would touch.
    #[serde(default)]
    pub affected_count: u64,
    /// A bounded sample of affected record identifiers.
    #[serde(default)]
    pub sample_ids: Vec<String>,
    /// Optional human-readable one-liner.
    #[serde(default)]
    pub summary: Option<String>,
    /// App-defined preview payload (e.g. a diff).
    #[serde(default)]
    pub extensions: JsonMap,
}

/// A validated proposal, ready to render (spec §6.4). Immutable once emitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionProposal {
    /// Agent-generated, opaque, unique per session.
    pub proposal_id: String,
    /// A registered action ID.
    pub action_id: String,
    /// Fully filled params: context-sourced + validated utterance-sourced.
    pub params: JsonMap,
    /// A registered block type (normally the action's).
    pub block_type: String,
    /// Typed slot values for that block.
    pub slots: JsonMap,
    /// Required for mutating actions.
    #[serde(default)]
    pub preview: Option<DryRunPreview>,
    /// The context snapshot this proposal was built against.
    pub context_seq: u64,
    /// Correlates to the chat turn that produced it.
    #[serde(default)]
    pub turn_msg_id: Option<String>,
    /// The `RequestSuggestion` that produced it (spec §6.3); `None` for a
    /// chat turn, and then omitted from the JSON encoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// How a suggestion request ended (spec §6.3, suggestion contract). A plain
/// string on the wire; a frontend treats a status it does not know as
/// `none`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionStatus {
    /// The request produced something: a validated value at a value point,
    /// or at least one emitted proposal at an action point.
    Suggested,
    /// The model had nothing to suggest, or what it suggested did not pass
    /// validation.
    None,
    /// The request could not be served: an unregistered suggestion point,
    /// or the model could not be reached.
    Failed,
}

impl fmt::Display for SuggestionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Suggested => "suggested",
            Self::None => "none",
            Self::Failed => "failed",
        })
    }
}

/// Messages from the agent to the app frontend (spec §6.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// Assistant prose.
    ChatMessage {
        /// Agent-generated message ID.
        msg_id: String,
        /// Message content.
        text: String,
        /// Marks turn completion (bindings may stream deltas).
        done: bool,
    },
    /// A validated proposal, ready to render.
    ActionProposal(ActionProposal),
    /// Lifecycle transition after emission (spec §7).
    ProposalStateChanged {
        /// The proposal that changed.
        proposal_id: String,
        /// New state.
        state: ProposalState,
        /// Optional explanation (expiry cause, handler error, …).
        #[serde(default)]
        reason: Option<String>,
        /// Handler result for `executed`.
        #[serde(default)]
        result: Option<serde_json::Value>,
    },
    /// Stream- or turn-level errors that are not proposal state changes.
    Error {
        /// Machine-readable code.
        code: String,
        /// Human-readable message.
        message: String,
        /// Whether the session can continue. After an error with
        /// `recoverable: false` the session is over: the binding processes
        /// no further client message and closes the stream.
        recoverable: bool,
    },
    /// Closes a `RequestSuggestion` (spec §6.3): exactly one per request,
    /// always its last message. A problem with the request is reported
    /// here, never as an `Error`.
    SuggestionResult {
        /// The request this result closes.
        request_id: String,
        /// The request's suggestion point, echoed.
        suggestion_id: String,
        /// How the request ended.
        status: SuggestionStatus,
        /// The validated value; only with `suggested` at a value point, and
        /// omitted from the JSON encoding otherwise. The agent never applies
        /// it (spec §12, invariant 18).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<serde_json::Value>,
        /// The proposals this request emitted, in order; empty at a value
        /// point.
        proposal_ids: Vec<String>,
        /// The model's own words with `none`, the reason with `failed`.
        #[serde(default)]
        note: Option<String>,
    },
}

impl ServerEvent {
    /// The wire tag of this event, for logging and metrics.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ChatMessage { .. } => "chat_message",
            Self::ActionProposal(_) => "action_proposal",
            Self::ProposalStateChanged { .. } => "proposal_state_changed",
            Self::Error { .. } => "error",
            Self::SuggestionResult { .. } => "suggestion_result",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod serde_round_trip {
        use super::*;

        #[test]
        fn client_event_is_internally_tagged() {
            let event = ClientEvent::ConfirmAction {
                proposal_id: "prop-1".to_owned(),
            };

            let json = serde_json::to_value(&event).expect("serialize");

            assert_eq!(
                json,
                serde_json::json!({"type": "confirm_action", "proposal_id": "prop-1"})
            );
        }

        #[test]
        fn server_event_proposal_round_trips() {
            let event = ServerEvent::ActionProposal(ActionProposal {
                proposal_id: "prop-1".to_owned(),
                action_id: "transaction.coBuyer.remove".to_owned(),
                params: JsonMap::new(),
                block_type: "confirm".to_owned(),
                slots: JsonMap::new(),
                preview: None,
                context_seq: 7,
                turn_msg_id: None,
                request_id: None,
            });

            let json = serde_json::to_string(&event).expect("serialize");
            let back: ServerEvent = serde_json::from_str(&json).expect("deserialize");

            assert_eq!(back, event);
        }

        #[test]
        fn kinds_name_every_client_event_variant() {
            let context = Context::default();
            let tags: Vec<String> = [
                ClientEvent::Init {
                    spec_version: "0.1".to_owned(),
                    context: context.clone(),
                },
                ClientEvent::ContextUpdate {
                    context,
                    context_seq: 1,
                },
                ClientEvent::UserMessage {
                    text: String::new(),
                    client_msg_id: String::new(),
                },
                ClientEvent::ConfirmAction {
                    proposal_id: String::new(),
                },
                ClientEvent::RejectAction {
                    proposal_id: String::new(),
                    reason: None,
                },
                ClientEvent::RequestSuggestion {
                    suggestion_id: String::new(),
                    request_id: String::new(),
                },
            ]
            .iter()
            .map(|event| {
                let tag = serde_json::to_value(event).expect("serialize")["type"].clone();
                assert_eq!(tag, event.kind(), "kind() is the serde tag");
                event.kind().to_owned()
            })
            .collect();

            assert_eq!(tags, ClientEvent::KINDS);
        }

        #[test]
        fn a_chat_proposal_omits_request_id_and_a_suggested_one_carries_it() {
            let proposal = ActionProposal {
                proposal_id: "prop-1".to_owned(),
                action_id: "note.create".to_owned(),
                params: JsonMap::new(),
                block_type: "confirm".to_owned(),
                slots: JsonMap::new(),
                preview: None,
                context_seq: 0,
                turn_msg_id: None,
                request_id: None,
            };

            let chat = serde_json::to_value(&proposal).expect("serialize");
            let suggested = serde_json::to_value(ActionProposal {
                request_id: Some("rq-1".to_owned()),
                ..proposal
            })
            .expect("serialize");

            assert!(chat.get("request_id").is_none(), "{chat}");
            assert_eq!(suggested["request_id"], "rq-1");
        }

        #[test]
        fn a_suggestion_result_omits_an_empty_value_and_writes_status_as_a_string() {
            let event = ServerEvent::SuggestionResult {
                request_id: "rq-1".to_owned(),
                suggestion_id: "note.title.suggest".to_owned(),
                status: SuggestionStatus::None,
                value: None,
                proposal_ids: Vec::new(),
                note: None,
            };

            let json = serde_json::to_value(&event).expect("serialize");

            assert_eq!(
                json,
                serde_json::json!({
                    "type": "suggestion_result",
                    "request_id": "rq-1",
                    "suggestion_id": "note.title.suggest",
                    "status": "none",
                    "proposal_ids": [],
                    "note": null,
                })
            );
            assert_eq!(event.kind(), "suggestion_result");
        }
    }
}
