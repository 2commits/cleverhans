//! The demo webhook host answers §14.10 `read_view` with the registry's own
//! view readers, checked with the host-check replayer.

use cleverhans_conformance::{HostCheckOutcome, HostCheckTarget, HostVector, run_host_vector};
use cleverhans_demo::host::router;
use cleverhans_demo::registry::Store;
use serde_json::json;

const SECRET: &str = "demo-host-test-secret";

async fn spawn_host() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router(Store::seeded(), SECRET.to_owned()))
            .await
            .expect("serve");
    });
    format!("http://{addr}")
}

fn read_view(
    view_id: &str,
    params: serde_json::Value,
    expect: serde_json::Value,
) -> serde_json::Value {
    json!({
        "endpoint": "read_view", "auth": "valid",
        "body": { "webhook_version": 1, "kind": "read_view", "session_id": "s_demo",
                  "view_id": view_id, "params": params,
                  "principal": { "$ref": "PRIN" } },
        "expect": expect
    })
}

#[tokio::test]
async fn the_demo_host_reads_both_views_and_refuses_what_it_cannot_read() {
    let base_url = spawn_host().await;
    let vector: HostVector = serde_json::from_value(json!({
        "name": "demo_read_view",
        "layer": "webhook-host",
        "fixture": "demo",
        "requests": [
            { "endpoint": "verify_session", "auth": "valid",
              "body": { "webhook_version": 1, "session_id": "s_demo", "headers": {} },
              "expect": { "status": 200, "body": { "principal": { "$bind": "PRIN" } } } },
            { "endpoint": "authorize", "auth": "valid",
              "body": { "webhook_version": 1, "kind": "authorize", "session_id": "s_demo",
                        "action_id": "document.open", "params": { "documentId": "doc-1" },
                        "principal": { "$ref": "PRIN" } },
              "expect": { "status": 200, "body": { "decision": "allow" } } },
            read_view(
                "document.open",
                json!({ "documentId": "doc-1" }),
                json!({ "status": 200,
                        "body": { "outcome": "data",
                                  // No record IDs in view data (spec §4.4).
                                  "data": { "$keys": ["title", "status", "text"],
                                            "title": "Q3 Planning",
                                            "status": "draft" } } }),
            ),
            read_view(
                "documents.list",
                json!({}),
                json!({ "status": 200,
                        "body": { "outcome": "data",
                                  "data": { "documents": [
                                      { "title": "Q3 Planning" },
                                      { "title": "Launch Checklist" },
                                      { "title": "Retro Notes" } ] } } }),
            ),
            read_view(
                "document.open",
                json!({ "documentId": "doc-404" }),
                json!({ "status": 200, "body": { "outcome": "rejected" } }),
            ),
            read_view(
                "document.secret",
                json!({}),
                json!({ "status": 404 }),
            ),
            { "endpoint": "read_view", "auth": "invalid",
              "body": { "webhook_version": 1, "kind": "read_view", "session_id": "s_demo",
                        "view_id": "documents.list", "params": {},
                        "principal": { "$ref": "PRIN" } },
              "expect": { "status": 401 } }
        ]
    }))
    .expect("vector");

    let outcome = run_host_vector(&HostCheckTarget::new(base_url, SECRET), &vector).await;

    assert_eq!(outcome, Ok(HostCheckOutcome::Passed));
}
