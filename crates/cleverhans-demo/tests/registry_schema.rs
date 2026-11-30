//! Pins `registry.json` as the single source of truth: the built registry
//! must round-trip to exactly the committed document, the committed
//! codegen outputs must match what the document generates, and the
//! views-free `registry.serve.json` must be the same document without its
//! views.

use cleverhans_codegen::{python_schema_module, rust_schema_module, typescript_schema_module};
use cleverhans_demo::registry::{Store, build_registry, demo_schema};
use serde_json::Value;

fn repo_file(relative: &str) -> String {
    let path = format!("{}/{relative}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path}: {err}"))
}

#[test]
fn registry_json_is_canonical_for_the_built_registry() {
    let built = build_registry(&Store::seeded()).schema();

    assert_eq!(
        built,
        demo_schema(),
        "registry.json and the built registry disagree — edit registry.json, \
         not the builder"
    );
}

#[test]
fn committed_typescript_module_is_fresh() {
    let schema = demo_schema();

    let generated = typescript_schema_module(&schema);

    assert_eq!(
        repo_file("../../typescript/playground/src/generated/registry.ts"),
        generated,
        "generated TS is stale — run `pnpm codegen`"
    );
}

#[test]
fn committed_rust_module_is_fresh() {
    let schema = demo_schema();

    let generated = rust_schema_module(&schema);

    assert_eq!(
        repo_file("src/generated.rs"),
        generated,
        "generated Rust is stale — run `cargo run -p cleverhans-codegen -- \
         --schema crates/cleverhans-demo/registry.json --rs \
         crates/cleverhans-demo/src/generated.rs`"
    );
}

#[test]
fn committed_python_module_is_fresh() {
    let schema = demo_schema();

    let generated = python_schema_module(&schema);

    assert_eq!(
        repo_file("../../python/generated/registry.py"),
        generated,
        "generated Python is stale — run `pnpm codegen`"
    );
}

/// `cleverhans serve` refuses a registry with views (the §14 contract has
/// no view reader yet), so the serve path uses `registry.serve.json`: this
/// document without its views and without the suggestion points that read
/// them. Edit `registry.json`, then copy the change over.
#[test]
fn serve_registry_is_the_registry_without_views() {
    let mut expected: Value =
        serde_json::from_str(&repo_file("registry.json")).expect("registry.json is JSON");
    let document = expected.as_object_mut().expect("an object");
    document.remove("views");
    if let Some(Value::Array(points)) = document.get_mut("suggestions") {
        points.retain(|point| {
            point["views"]
                .as_array()
                .is_none_or(|views| views.is_empty())
        });
        if points.is_empty() {
            document.remove("suggestions");
        }
    }

    let serve: Value = serde_json::from_str(&repo_file("registry.serve.json"))
        .expect("registry.serve.json is JSON");

    assert_eq!(
        serve, expected,
        "registry.serve.json is out of step with registry.json — copy the change over, \
         leaving out views and the suggestion points that read them"
    );
}

/// The serve path works end to end at assembly: `cleverhans serve` builds
/// from `registry.serve.json` and the demo's `serve.cleverhans.toml`, and
/// refuses `registry.json` because it declares views.
#[tokio::test]
async fn cleverhans_serve_builds_from_the_serve_registry_only() {
    use std::sync::Arc;

    use cleverhans_core::test_util::ScriptedLlm;
    use cleverhans_serve::config::Config;
    use cleverhans_serve::{build_app, load_schema};

    let mut config =
        Config::from_toml(&repo_file("serve.cleverhans.toml")).expect("serve.cleverhans.toml");
    // The secret is read from the environment at startup; this test only
    // assembles the service.
    config.upstream.danger_allow_missing_secret = true;
    config.upstream.secret_env = "CLEVERHANS_DEMO_TEST_UNSET_SECRET".to_owned();
    let build = |file: &str| {
        let schema = load_schema(&repo_file(file)).expect("registry loads");
        let resolved = config.resolve(&schema).expect("config resolves");
        build_app(&resolved, &schema, Arc::new(ScriptedLlm::new([]))).map(|_| ())
    };

    build("registry.serve.json").expect("the serve registry builds");
    let refused = build("registry.json").expect_err("views are refused");
    assert!(
        refused.to_string().contains("document.open"),
        "unexpected refusal: {refused}"
    );
}
