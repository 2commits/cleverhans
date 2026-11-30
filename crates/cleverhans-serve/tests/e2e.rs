//! End-to-end over the real transport: the assembled service (scripted
//! LLM), a MockHost upstream, and a genuine WebSocket client driving
//! init → user_message → action_proposal → confirm_action → executed, and
//! a chat turn that reads views over §14.10.

use std::net::SocketAddr;
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use cleverhans_conformance::fixture::AuthzScript;
use cleverhans_conformance::mock_host::{
    HostBehavior, HostResponse, HostScript, default_principal,
};
use cleverhans_conformance::{Fixture, MockHost};
use cleverhans_serve::config::Config;
use cleverhans_serve::{build_app, load_schema};

fn fixture() -> Fixture {
    let path = format!(
        "{}/../../spec/vectors/fixtures/co-buyer.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("read fixture")).expect("fixture")
}

fn registry_json() -> String {
    // The fixture wraps the registry document; the service loads the
    // document itself.
    let raw: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../../spec/vectors/fixtures/co-buyer.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("read fixture"),
    )
    .expect("parse fixture");
    raw["registry"].to_string()
}

const SECRET: &str = "e2e-secret";

fn config_toml(upstream: &str) -> String {
    format!(
        r#"
[upstream]
base_url = "{upstream}"
secret_env = "E2E_SECRET"

[auth]
verify = "POST /cleverhans/verify_session"

[authz]
endpoint = "POST /cleverhans/authorize"

[llm]
provider = "scripted"
script = [[{{ tool_call = {{ name = "transaction.coBuyer.remove", arguments = {{}} }} }}]]

[actions."*"]
execute = "POST /cleverhans/execute"
dry_run = "POST /cleverhans/dry_run"

[actions."transaction.coBuyer.remove".slots]
title = {{ const = "Remove co-buyer" }}
detail = {{ preview = "summary" }}

[actions."transaction.setCountry".slots]
title = {{ const = "Set country" }}
"#
    )
}

async fn serve_app(host: &MockHost) -> SocketAddr {
    // SAFETY: test-only env mutation, name unique to this test binary.
    unsafe { std::env::set_var("E2E_SECRET", SECRET) };
    let schema = load_schema(&registry_json()).expect("schema");
    let config = Config::from_toml(&config_toml(&host.base_url())).expect("config");
    let resolved = config.resolve(&schema).expect("resolve");
    let llm = cleverhans::llm::build_llm(config.llm.resolve().expect("llm"));
    let app = build_app(&resolved, &schema, llm).expect("build app");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    addr
}

async fn next_event(
    ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Value {
    loop {
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("event within 5s")
            .expect("stream open")
            .expect("frame");
        if let Message::Text(text) = message {
            let event: Value = serde_json::from_str(&text).expect("event JSON");
            // Skip streaming deltas; assert on authoritative events only.
            if event["type"] == "chat_message" && event["done"] == false {
                continue;
            }
            return event;
        }
    }
}

#[tokio::test]
async fn full_confirm_flow_executes_through_the_webhooks() {
    let host = MockHost::spawn(fixture(), AuthzScript::default(), HostScript::new(), SECRET).await;
    let addr = serve_app(&host).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/agent"))
        .await
        .expect("upgrade accepted");

    ws.send(Message::Text(
        json!({"type": "init", "spec_version": "0.1.0-draft",
               "context": {"route": "/transactions/tx_581",
                            "selected_record_id": "tx_581", "view_type": "detail"}})
        .to_string(),
    ))
    .await
    .expect("send init");
    ws.send(Message::Text(
        json!({"type": "user_message", "text": "remove the co-buyer", "client_msg_id": "c-1"})
            .to_string(),
    ))
    .await
    .expect("send message");

    let proposal = next_event(&mut ws).await;
    assert_eq!(proposal["type"], "action_proposal", "got {proposal}");
    assert_eq!(proposal["action_id"], "transaction.coBuyer.remove");
    assert_eq!(proposal["params"], json!({"transactionId": "tx_581"}));
    assert_eq!(proposal["slots"]["title"], "Remove co-buyer");
    assert_eq!(proposal["preview"]["affected_count"], 1);

    ws.send(Message::Text(
        json!({"type": "confirm_action", "proposal_id": proposal["proposal_id"]}).to_string(),
    ))
    .await
    .expect("send confirm");

    let executed = next_event(&mut ws).await;
    assert_eq!(executed["type"], "proposal_state_changed", "got {executed}");
    assert_eq!(executed["state"], "executed");
    assert_eq!(executed["result"], json!({"removed": true}));

    // The host saw the verbatim principal from verify_session on execute.
    let deliveries = host.deliveries.lock().expect("deliveries");
    let execute = deliveries
        .iter()
        .find(|delivery| delivery.endpoint == "execute")
        .expect("an execute delivery");
    assert_eq!(execute.body["principal"], default_principal());
    assert_eq!(execute.headers["authorization"], format!("Bearer {SECRET}"));
}

#[tokio::test]
async fn signed_deliveries_pass_a_host_that_requires_signatures() {
    // SAFETY: test-only env mutation, name unique to this test binary.
    unsafe { std::env::set_var("E2E_SIGNING_KEY", "e2e-signing-key") };
    let host = MockHost::spawn_at(
        fixture(),
        AuthzScript::default(),
        HostScript::new(),
        SECRET,
        Some("e2e-signing-key"),
        "127.0.0.1:0",
    )
    .await;
    let schema = load_schema(&registry_json()).expect("schema");
    let toml = config_toml(&host.base_url()).replace(
        "secret_env = \"E2E_SECRET\"",
        "secret_env = \"E2E_SECRET\"\nsigning_key_env = \"E2E_SIGNING_KEY\"",
    );
    unsafe { std::env::set_var("E2E_SECRET", SECRET) };
    let config = Config::from_toml(&toml).expect("config");
    let resolved = config.resolve(&schema).expect("resolve");
    let llm = cleverhans::llm::build_llm(config.llm.resolve().expect("llm"));
    let app = build_app(&resolved, &schema, llm).expect("build app");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/agent"))
        .await
        .expect("signed verify_session accepted");
    ws.send(Message::Text(
        json!({"type": "init", "spec_version": "0.1.0-draft",
               "context": {"route": "/transactions/tx_581",
                            "selected_record_id": "tx_581", "view_type": "detail"}})
        .to_string(),
    ))
    .await
    .expect("send init");
    ws.send(Message::Text(
        json!({"type": "user_message", "text": "remove the co-buyer", "client_msg_id": "c-1"})
            .to_string(),
    ))
    .await
    .expect("send message");
    let proposal = next_event(&mut ws).await;
    assert_eq!(proposal["type"], "action_proposal", "got {proposal}");
    ws.send(Message::Text(
        json!({"type": "confirm_action", "proposal_id": proposal["proposal_id"]}).to_string(),
    ))
    .await
    .expect("send confirm");
    let executed = next_event(&mut ws).await;
    assert_eq!(executed["state"], "executed", "got {executed}");

    // Every delivery to the signature-requiring host carried a signature.
    let deliveries = host.deliveries.lock().expect("deliveries");
    assert!(!deliveries.is_empty());
    for delivery in deliveries.iter() {
        assert!(
            delivery.headers.contains_key("x-cleverhans-signature"),
            "unsigned delivery to {}",
            delivery.endpoint
        );
    }
}

#[tokio::test]
async fn build_slots_route_lets_the_host_author_the_card() {
    // MockHost's build_slots evaluates the fixture's slot script server-side
    // (title const + detail from the dry-run summary), so a host-authored
    // card proves the §14.9 path end to end.
    let host = MockHost::spawn(fixture(), AuthzScript::default(), HostScript::new(), SECRET).await;
    let toml = config_toml(&host.base_url()).replace(
        "[actions.\"transaction.coBuyer.remove\".slots]\ntitle = { const = \"Remove co-buyer\" }\ndetail = { preview = \"summary\" }",
        "[actions.\"transaction.coBuyer.remove\"]\nexecute = \"POST /cleverhans/execute\"\ndry_run = \"POST /cleverhans/dry_run\"\nbuild_slots = \"POST /cleverhans/build_slots\"",
    );
    unsafe { std::env::set_var("E2E_SECRET", SECRET) };
    let schema = load_schema(&registry_json()).expect("schema");
    let config = Config::from_toml(&toml).expect("config");
    let resolved = config.resolve(&schema).expect("resolve");
    assert!(
        resolved.actions["transaction.coBuyer.remove"]
            .build_slots
            .is_some(),
        "toml rewrite must have produced a build_slots route"
    );
    let llm = cleverhans::llm::build_llm(config.llm.resolve().expect("llm"));
    let app = build_app(&resolved, &schema, llm).expect("build app");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/agent"))
        .await
        .expect("upgrade accepted");
    ws.send(Message::Text(
        json!({"type": "init", "spec_version": "0.1.0-draft",
               "context": {"route": "/transactions/tx_581",
                            "selected_record_id": "tx_581", "view_type": "detail"}})
        .to_string(),
    ))
    .await
    .expect("send init");
    ws.send(Message::Text(
        json!({"type": "user_message", "text": "remove the co-buyer", "client_msg_id": "c-1"})
            .to_string(),
    ))
    .await
    .expect("send message");

    let proposal = next_event(&mut ws).await;
    assert_eq!(proposal["type"], "action_proposal", "got {proposal}");
    // Host-authored: the fixture slot script sources detail from the
    // dry-run summary — content the declarative service config never held.
    assert_eq!(proposal["slots"]["title"], "Remove co-buyer");
    assert_eq!(
        proposal["slots"]["detail"],
        "Remove co-buyer Jane Doe from TX-581"
    );

    let deliveries = host.deliveries.lock().expect("deliveries");
    let build = deliveries
        .iter()
        .find(|delivery| delivery.endpoint == "build_slots")
        .expect("a build_slots delivery");
    assert_eq!(build.body["kind"], "build_slots");
    assert_eq!(build.body["preview"]["affected_count"], 1);
}

#[tokio::test]
async fn refused_verification_refuses_the_upgrade_with_the_same_status() {
    let overrides: HostScript = [(
        "verify_session".to_owned(),
        vec![HostBehavior {
            respond: Some(HostResponse {
                status: 401,
                body: json!({"reason": "expired session"}),
            }),
            timeout: false,
        }],
    )]
    .into();
    let host = MockHost::spawn(fixture(), AuthzScript::default(), overrides, SECRET).await;
    let addr = serve_app(&host).await;

    let err = tokio_tungstenite::connect_async(format!("ws://{addr}/agent"))
        .await
        .expect_err("upgrade must be refused");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), 401);
        }
        other => panic!("expected an HTTP refusal, got {other:?}"),
    }
}

/// The `notes-views` fixture: views served by the mock host's read_view.
fn views_fixture() -> (Fixture, String) {
    let raw: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../../spec/vectors/fixtures/notes-views.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("read fixture"),
    )
    .expect("parse fixture");
    let registry = raw["registry"].to_string();
    (serde_json::from_value(raw).expect("fixture"), registry)
}

fn views_config_toml(upstream: &str) -> String {
    format!(
        r#"
[upstream]
base_url = "{upstream}"
secret_env = "E2E_SECRET"

[auth]
verify = "POST /cleverhans/verify_session"

[authz]
endpoint = "POST /cleverhans/authorize"

[llm]
provider = "scripted"
script = []

[actions."*"]
execute = "POST /cleverhans/execute"

[actions."note.archive".slots]
title = {{ const = "Archive note" }}

[views."*"]
read = "POST /cleverhans/read_view"
"#
    )
}

#[tokio::test]
async fn a_chat_turn_shows_the_views_the_host_reads_and_not_the_one_it_rejects() {
    use cleverhans_conformance::fixture::{LlmItem, ScriptedLlm};

    let (fixture, registry) = views_fixture();
    // The host refuses the first read (`note.open`) and serves the second
    // (`note.recent`) from the fixture's view script.
    let overrides: HostScript = [(
        "read_view".to_owned(),
        vec![
            HostBehavior {
                respond: Some(HostResponse {
                    status: 200,
                    body: json!({"outcome": "rejected", "reason": "under legal hold"}),
                }),
                timeout: false,
            },
            HostBehavior {
                respond: None,
                timeout: false,
            },
        ],
    )]
    .into();
    let host = MockHost::spawn(fixture, AuthzScript::default(), overrides, SECRET).await;
    // SAFETY: test-only env mutation, name unique to this test binary.
    unsafe { std::env::set_var("E2E_SECRET", SECRET) };
    let schema = load_schema(&registry).expect("schema");
    let config = Config::from_toml(&views_config_toml(&host.base_url())).expect("config");
    let resolved = config.resolve(&schema).expect("resolve");
    let llm = Arc::new(ScriptedLlm::new(&[vec![LlmItem::Text(
        "You wrote a budget draft.".to_owned(),
    )]]));
    let app = build_app(&resolved, &schema, Arc::clone(&llm) as _).expect("build app");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/agent"))
        .await
        .expect("upgrade accepted");
    ws.send(Message::Text(
        json!({"type": "init", "spec_version": "0.1.0-draft",
               "context": {"route": "/notes/n-1", "selected_record_id": "n-1",
                           "view_type": "detail", "views": ["note.open", "note.recent"]}})
        .to_string(),
    ))
    .await
    .expect("send init");
    ws.send(Message::Text(
        json!({"type": "user_message", "text": "what did I write lately?", "client_msg_id": "c-1"})
            .to_string(),
    ))
    .await
    .expect("send message");

    // The turn still answers.
    let answer = next_event(&mut ws).await;
    assert_eq!(answer["type"], "chat_message", "got {answer}");
    assert_eq!(answer["text"], "You wrote a budget draft.");

    // The model was shown the data the host read, and nothing of the view
    // the host rejected: not its data, not the host's reason.
    let requests = llm.requests();
    assert_eq!(requests.len(), 1);
    let shown: String = requests[0]
        .messages
        .iter()
        .map(|turn| turn.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        shown.contains("Budget draft"),
        "view data not shown: {shown}"
    );
    assert!(
        !shown.contains("Plan the sprint"),
        "rejected view shown: {shown}"
    );
    assert!(
        !shown.contains("legal hold"),
        "refusal reason shown: {shown}"
    );

    // Each view was authorized with its ID before its read.
    let deliveries = host.deliveries.lock().expect("deliveries");
    let calls: Vec<(String, String)> = deliveries
        .iter()
        .map(|delivery| {
            let id = delivery.body["view_id"]
                .as_str()
                .or_else(|| delivery.body["action_id"].as_str())
                .unwrap_or_default()
                .to_owned();
            (delivery.endpoint.clone(), id)
        })
        .collect();
    let call = |endpoint: &str, id: &str| (endpoint.to_owned(), id.to_owned());
    assert_eq!(
        calls,
        vec![
            call("verify_session", ""),
            call("authorize", "note.open"),
            call("read_view", "note.open"),
            call("authorize", "note.recent"),
            call("read_view", "note.recent"),
        ]
    );
    let read = deliveries
        .iter()
        .find(|delivery| delivery.endpoint == "read_view")
        .expect("a read_view delivery");
    assert_eq!(read.body["params"], json!({"noteId": "n-1"}));
    assert_eq!(read.body["principal"], default_principal());
    assert_eq!(read.headers["authorization"], format!("Bearer {SECRET}"));
}

#[tokio::test]
async fn a_registry_view_without_a_read_route_is_refused_at_startup() {
    let (_, registry) = views_fixture();
    // SAFETY: test-only env mutation, name unique to this test binary.
    unsafe { std::env::set_var("E2E_SECRET", SECRET) };
    let schema = load_schema(&registry).expect("schema");
    let toml = views_config_toml("http://127.0.0.1:9")
        .replace("[views.\"*\"]\nread = \"POST /cleverhans/read_view\"\n", "");

    let err = Config::from_toml(&toml)
        .expect("config")
        .resolve(&schema)
        .expect_err("views without read routes");

    assert!(err.to_string().contains("note.broken"), "got {err}");
}
