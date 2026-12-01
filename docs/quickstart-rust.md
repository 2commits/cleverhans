# Rust quickstart (axum)

```toml
[dependencies]
cleverhans = { version = "0.1", features = ["ws", "anthropic"] }

[dev-dependencies]
cleverhans = { version = "0.1", features = ["test-util"] }
```

The complete runnable version of everything below is
[`crates/cleverhans/examples/mount_axum.rs`](../crates/cleverhans/examples/mount_axum.rs):

```sh
cargo run -p cleverhans --example mount_axum --features "ws test-util"
```

## 1. Author the registry document

`registry.json` declares blocks (UI card types + slot schemas) and actions
(id, description, params, `mutates`, `authz_key`). Params with
`source: "context"` are filled by the framework from your app context — the
model never sees or writes them; `source: "utterance"` params are the only
ones the model fills. Map context params at the bottom:

```json
{
  "spec_version": "0.1",
  "blocks": [
    { "block_type": "confirm",
      "slots": [{ "name": "title", "type": "string", "required": true }] }
  ],
  "actions": [
    { "id": "record.archive",
      "description": "Archive the currently selected record",
      "params": [
        { "name": "recordId", "type": "string", "source": "context", "required": true }
      ],
      "block_type": "confirm", "mutates": true, "authz_key": "record.archive" }
  ],
  "context_params": { "recordId": "selected_record_id" }
}
```

## 2. Bind handlers, build the agent

```rust
use std::sync::Arc;
use cleverhans::prelude::*;

let schema = RegistrySchema::from_json(include_str!("../registry.json"))?;
let context_resolver = schema.context_resolver()?; // unmapped params fail at startup

let registry = RegistryBuilder::from_schema(schema)
    .bind("record.archive", |action| action
        .handler(|params: JsonMap, user: MyUser| async move {
            // your app's normal, already-authorized execution path
            Ok(serde_json::json!({ "archived": params["recordId"] }))
        })
        .dry_run(|params: JsonMap, _: MyUser| async move {
            Ok(DryRunPreview { affected_count: 1, ..Default::default() })
        })
        .static_slots(slots! { "title": "Archive record" }))
    .build()?;

let agent = Arc::new(Agent::new(
    Arc::new(registry),
    cleverhans::llm::from_env()?,   // ANTHROPIC_API_KEY, OLLAMA_MODEL, or OPENAI_*
    Arc::new(AllowAll),             // or a closure / trait impl over your permissions
    Arc::new(context_resolver),
));
```

Every `mutates: true` action needs a `.dry_run(...)` — the side-effect-free
preview users confirm against; `.build()` rejects otherwise. Handlers are
closures, structs (`#[async_trait] impl ActionHandler<P>` — `async_trait` is
re-exported from the prelude), or `typed_handler` over codegen'd param
structs (see [Adding an action](adding-actions.md)).

`from_env` takes the first provider it finds: `OLLAMA_MODEL` (feature
`ollama`), then `OPENAI_BASE_URL` + `OPENAI_MODEL` (feature `openai`, any
OpenAI-compatible server — e.g. vLLM:
`OPENAI_BASE_URL=http://localhost:8000/v1 OPENAI_MODEL=<model>`, plus
`OPENAI_API_KEY` if the server wants one), then `ANTHROPIC_API_KEY`.
The chosen provider also reads `<PROVIDER>_TIMEOUT_SECS`, the deadline of a
whole completion (default 60), and `<PROVIDER>_IDLE_TIMEOUT_SECS`, the
longest wait for the next piece of a streamed answer (default 30), with
`OLLAMA_`, `OPENAI_` or `ANTHROPIC_` as prefix. A value that is not a
positive whole number of seconds fails `from_env`.

## 3. Mount

Your existing auth middleware already inserts your user type as an axum
`Extension`? One line:

```rust
let app = Router::new()
    .merge(cleverhans::ws::agent_router_from_extension("/agent", agent))
    .layer(my_auth_layer);
```

Header/cookie auth at upgrade instead: implement `PrincipalExtractor` and use
`agent_router("/agent", agent, Arc::new(MyExtractor))`. The routers select the
subprotocol `cleverhans.v0.1` (`cleverhans::ws::SUBPROTOCOL`) whenever the
client offers it; a token the frontend passes in `protocols` reaches your
extractor through `cleverhans::ws::offered_subprotocols(&headers)`. When a
non-recoverable error ends the session (`init_required`,
`unsupported_spec_version`), the routers close the socket with code `1008` and
the error code as the reason.

### Behind a proxy that forwards plain HTTP

Choose the HTTP + NDJSON binding (feature `http`) instead of the WebSocket
when the browser reaches your backend only through a server-side proxy that
forwards plain HTTP requests and streams bodies, but cannot carry a
WebSocket upgrade. Choose it too when every request must carry its own
credential: a token that is refreshed while the session lives, or
permissions that must apply as soon as they change. Each client message is
one `POST`, and the answer streams the server messages back as
newline-delimited JSON (spec §11).

```rust
use cleverhans::http::HttpBinding;

let app = Router::new()
    .merge(
        HttpBinding::from_extension(agent, |user: &MyUser| user.id.to_string())
            .router("/api/assistant"),
    )
    .layer(my_auth_layer);
```

The router serves `POST /api/assistant/sessions` and
`POST /api/assistant/sessions/{session_id}/events`. Your middleware runs on
every request, so the principal is fresh each time. The closure is the
owner key: it tells whose session a principal opens. Return a stable
identity such as the user ID, never a token. A request whose owner key is
not the session's gets `404`, as an unknown session does; otherwise its
principal replaces the session's principal before the message is handled.
`HttpBinding::new(agent, Arc::new(MyExtractor), owner_key)` takes the
WebSocket binding's `PrincipalExtractor` instead of a middleware, and
`HttpBinding::new_async` an `AsyncPrincipalExtractor`.

Sessions live in this process's memory: with several backend instances,
route one session's requests to one instance. They expire after 30 minutes
without a request (`.idle_timeout(..)`); one user holds at most 5, and a
sixth removes that user's least recently used one
(`.max_sessions_per_owner(..)`); at 10 000 in total a new one gets `503`
(`.max_sessions(..)`); a request body over 64 KiB gets `413`
(`.body_limit(..)`). The store keeps the principal value, so do not put a
token in your principal type unless your handlers need it.

The proxy must stream the answer instead of buffering it, or chat text
arrives all at once at the end of the turn. On the frontend, use
`createHttpTransport({ baseUrl: "/api/assistant" })`
([React quickstart](quickstart-react.md)).

Non-axum hosts: `cleverhans-ws-core::run_session` over any socket you own. It
returns a `SessionExit`; on `SessionExit::Ended(end)` close the socket with
`end.close_code()` and `end.close_reason()`, and select
`cleverhans_ws_core::SUBPROTOCOL` at the upgrade when the client offers it.

## 4. Test offline

`ScriptedLlm` (feature `test-util`) replaces the model with a script and
drives the real propose → confirm → execute pipeline — fast, offline, exact.
Then measure action-mapping accuracy against a live model with the `evals`
feature. See the [facade README](../crates/cleverhans/README.md).
