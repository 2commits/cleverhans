//! The demo's views and suggestion points through the agent loop, with a
//! scripted model: what the model is shown, and what comes back.

use std::sync::Arc;

use cleverhans::prelude::*;
use cleverhans_core::seams::{ChatRole, CompletionItem, CompletionRequest};
use cleverhans_core::test_util::ScriptedLlm;
use cleverhans_demo::generated::{suggestion_ids, view_ids};
use cleverhans_demo::registry::{DemoUser, Store, build_registry, context_resolver};
use serde_json::json;

fn agent(llm: Arc<ScriptedLlm>, store: &Store) -> Agent<DemoUser> {
    Agent::new(
        Arc::new(build_registry(store)),
        llm,
        Arc::new(AllowAll),
        Arc::new(context_resolver()),
    )
}

fn user() -> DemoUser {
    DemoUser {
        name: "test".to_owned(),
    }
}

fn context(document: &str, views: &[&str]) -> Context {
    Context {
        route: format!("/documents/{document}"),
        selected_record_id: Some(document.to_owned()),
        view_type: Some("detail".to_owned()),
        views: views.iter().map(|view| (*view).to_owned()).collect(),
        ..Context::default()
    }
}

/// Everything the model was shown outside the system turns.
fn shown(request: &CompletionRequest) -> String {
    request
        .messages
        .iter()
        .filter(|turn| turn.role != ChatRole::System)
        .map(|turn| turn.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn start(agent: &Agent<DemoUser>, context: Context) -> Session<DemoUser> {
    let mut session = Session::new(user());
    let events = agent
        .handle(
            &mut session,
            ClientEvent::Init {
                spec_version: cleverhans::SPEC_VERSION.to_owned(),
                context,
            },
        )
        .await;
    assert!(events.is_empty(), "init answered: {events:?}");
    session
}

#[tokio::test]
async fn a_chat_turn_shows_the_open_document_and_the_list_without_ids() {
    let llm = Arc::new(ScriptedLlm::new([vec![CompletionItem::Text(
        "Two drafts.".to_owned(),
    )]]));
    let agent = agent(Arc::clone(&llm), &Store::seeded());
    let mut session = start(
        &agent,
        context(
            "doc-1",
            &[view_ids::DOCUMENT_OPEN, view_ids::DOCUMENTS_LIST],
        ),
    )
    .await;

    agent
        .handle(
            &mut session,
            ClientEvent::UserMessage {
                text: "which documents are drafts?".to_owned(),
                client_msg_id: "c-1".to_owned(),
            },
        )
        .await;

    let requests = llm.requests();
    let shown = shown(&requests[0]);
    for expected in [
        "Q3 Planning",
        "Draft goals for the third quarter",
        "Launch Checklist",
    ] {
        assert!(shown.contains(expected), "`{expected}` not shown:\n{shown}");
    }
    for id in ["doc-1", "doc-2", "doc-3"] {
        assert!(!shown.contains(id), "record ID `{id}` shown:\n{shown}");
    }
}

#[tokio::test]
async fn the_title_suggestion_reads_the_open_document_and_changes_nothing() {
    let llm = Arc::new(ScriptedLlm::new([vec![CompletionItem::ToolCall {
        name: suggestion_ids::DOCUMENT_TITLE_SUGGEST.to_owned(),
        arguments: slots! { "value": "Q3 Goals and Open Questions" },
    }]]));
    let store = Store::seeded();
    let agent = agent(Arc::clone(&llm), &store);
    let mut session = start(&agent, context("doc-1", &[])).await;

    let events = agent
        .handle(
            &mut session,
            ClientEvent::RequestSuggestion {
                suggestion_id: suggestion_ids::DOCUMENT_TITLE_SUGGEST.to_owned(),
                request_id: "rq-1".to_owned(),
            },
        )
        .await;

    assert_eq!(
        serde_json::to_value(&events).expect("events encode"),
        json!([{
            "type": "suggestion_result",
            "request_id": "rq-1",
            "suggestion_id": "document.title.suggest",
            "status": "suggested",
            "value": "Q3 Goals and Open Questions",
            "proposal_ids": [],
            "note": null,
        }])
    );
    assert!(shown(&llm.requests()[0]).contains("Draft goals for the third quarter"));
    // A suggested value is not applied (spec §12.18).
    assert_eq!(store.documents_json()[0]["title"], "Q3 Planning");
}

#[tokio::test]
async fn the_review_point_offers_only_publish_and_archive() {
    let llm = Arc::new(ScriptedLlm::new([vec![CompletionItem::ToolCall {
        name: "document.publish".to_owned(),
        arguments: JsonMap::new(),
    }]]));
    let agent = agent(Arc::clone(&llm), &Store::seeded());
    let mut session = start(&agent, context("doc-2", &[])).await;

    let events = agent
        .handle(
            &mut session,
            ClientEvent::RequestSuggestion {
                suggestion_id: suggestion_ids::DOCUMENT_REVIEW_SUGGEST.to_owned(),
                request_id: "rq-2".to_owned(),
            },
        )
        .await;

    let mut tools: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    tools.sort();
    assert_eq!(tools, ["document.archive", "document.publish"]);
    let ServerEvent::ActionProposal(proposal) = &events[0] else {
        panic!("expected a proposal first, got {events:?}");
    };
    assert_eq!(proposal.request_id.as_deref(), Some("rq-2"));
    assert_eq!(proposal.params["documentId"], "doc-2");
    assert!(matches!(
        events.last(),
        Some(ServerEvent::SuggestionResult {
            status: SuggestionStatus::Suggested,
            ..
        })
    ));
}

#[test]
fn every_eval_case_loads_and_names_registered_views_and_points() {
    let json = std::fs::read_to_string(format!("{}/eval-cases.json", env!("CARGO_MANIFEST_DIR")))
        .expect("read eval-cases.json");
    let cases = cleverhans::evals::load_cases(&json).expect("eval cases load");
    let registry = build_registry(&Store::seeded());

    for case in &cases {
        for view in &case.context.views {
            assert!(
                registry.view(view).is_some(),
                "{}: unknown view `{view}`",
                case.name
            );
        }
        if let Some(point) = &case.suggestion_id {
            assert!(
                registry.suggestion(point).is_some(),
                "{}: unknown suggestion point `{point}`",
                case.name
            );
        }
    }
    assert!(cases.iter().any(|case| case.suggestion_id.is_some()));
}
