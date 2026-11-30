//! Pins `registry.json` as the single source of truth: the built registry
//! must round-trip to exactly the committed document, the committed
//! codegen outputs must match what the document generates, and
//! `cleverhans serve` must build from it with the demo's serve config.

use cleverhans_codegen::{python_schema_module, rust_schema_module, typescript_schema_module};
use cleverhans_demo::registry::{Store, build_registry, demo_schema};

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

/// The serve path works end to end at assembly: `cleverhans serve` builds
/// from the full `registry.json` — views and the suggestion points that
/// read them included — and the demo's `serve.cleverhans.toml`, which
/// gives every view a read route (§14.10).
#[tokio::test]
async fn cleverhans_serve_builds_from_the_full_registry() {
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
    let schema = load_schema(&repo_file("registry.json")).expect("registry loads");
    assert!(!schema.views.is_empty(), "the demo registry declares views");

    let resolved = config.resolve(&schema).expect("config resolves");
    for view in &schema.views {
        assert!(
            resolved.views.contains_key(&view.id),
            "view `{}` has no read route",
            view.id
        );
    }
    let _router =
        build_app(&resolved, &schema, Arc::new(ScriptedLlm::new([]))).expect("the service builds");
}
