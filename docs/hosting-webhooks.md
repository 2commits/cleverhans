# Hosting CleverHans from any language — the webhook contract

Your backend isn't Rust, Node, or Python? Run the agent as a standalone
service and implement **four HTTP endpoints** in whatever language your app
is written in, plus `read_view` if your registry declares views. The service holds everything the framework owns (envelope,
validation, agent loop, LLM); your app keeps everything it owns (execution,
permissions, authentication). The normative contract is
[`spec/SPEC.md` §14](../spec/SPEC.md); this page is the practical walkthrough.

```
frontend (@cleverhans/react)
   │  WebSocket envelope            ← unchanged from the in-process topology
cleverhans serve                    ← the binary; registry.json + cleverhans.toml
   │  HTTP webhooks (§14)           ← Authorization: Bearer <service secret>
your app (Go, Java, C#, PHP, …)     ← four endpoints, your normal auth path
```

## 1. Implement the four endpoints

Think of these as a new **interface tier** over your existing services, not
new endpoints to duplicate: like a GraphQL resolver or gRPC handler beside
your REST controllers, each handler is a thin envelope delegating to the
same domain functions your current API calls. Business logic stays
single-sourced. The one genuinely new capability the tier asks of you is
`dry_run` — a permission-correct "what would this do?" your API probably
doesn't have yet, and the core of the propose-only safety model (§12.7).
Four handlers total is the floor: the request body always carries
`action_id`, so one execute route and one dry-run route dispatching
internally is fully conformant (per-action routes are optional ergonomics
via the config's `{action}` wildcard).

All POST, all JSON. Verify the `Authorization: Bearer <secret>` on every one
(spec §12.11), and reject an unknown `X-CleverHans-Webhook-Version` with
`400 {"error": "unsupported_webhook_version", "supported": [1]}`.

| Endpoint | You receive | You return |
|---|---|---|
| **verify_session** | the client's forwarded auth headers (`{"headers": {"cookie": …}}`) | `{"principal": <any JSON you like>}` or `401`/`403`. Called once per stream; the principal is echoed back to you verbatim on every later call — the agent never looks inside it. |
| **authorize** | `{action_id, params, principal}` | `{"decision": "allow"}` or `{"decision": "deny", "reason": "…"}`. Called at propose *and* confirm time. No per-action permissions? Return allow unconditionally. |
| **dry_run** | same shape, `kind: "dry_run"` | `{"outcome": "preview", "preview": {"affected_count": …, "sample_ids": […], "summary": "…"}}` or `{"outcome": "rejected", "reason": "…"}`. Must be side-effect-free and permission-correct. Only needed if you have `mutates: true` actions. |
| **execute** | same shape plus `idempotency_key`, `attempt` | `{"outcome": "executed", "result": <json>}` or `{"outcome": "rejected", "reason": "…"}`. |

**The one non-negotiable: execute is idempotent on `idempotency_key`**
(spec §12.14). A delivery timeout is retried with the *same* key; your
endpoint must return the first outcome (or perform the execution if it never
happened), never execute twice. Store the key with the outcome in the same
transaction as the mutation.

Machine-readable request/response schemas (codegen-friendly, JSON Schema
2020-12) live in [`spec/webhook/schemas/`](../spec/webhook/schemas/), and a
complete dependency-free reference host — CI-proven against `host-check`,
signatures included — in [`examples/node-host/`](examples/node-host/).

### Optional: host-authored slot content (`build_slots`)

Declarative slot tables (`const`/`param`/`preview`) cover fixed cards; when
a card needs computed text ("New title: …", "DK → NO"), give the action a
fifth endpoint (spec §14.9):

```toml
[actions."document.rename"]
execute = "POST /cleverhans/execute"
dry_run = "POST /cleverhans/dry_run"
build_slots = "POST /cleverhans/build_slots"   # wins over a slots table
```

You receive the common seam body plus `preview` (the dry-run result, or
`null` for non-mutating actions); you return `{"slots": {…}}`. Returned
slots still pass the block's slot schema — the closed rendered-UI
vocabulary is unchanged. Per-action opt-in; failures fail closed (no card
renders — a wrong card is a trust bug, silence beats guessing); never
retried. The host vector for it is optional: `host-check` reports SKIP,
not FAIL, if you don't implement it.

### Views: `read_view`

A registry that declares views (spec §4.4) shows the model app data that
the framework reads at the start of a turn. In the service topology each
read is a call to your `read_view` endpoint (spec §14.10). Your registry
has no views? Skip this section: the service never calls it.

For each view a turn reads, the service sends two calls, in this order:

1. **`authorize`**, the same request as for an action, with the view's ID
   in `action_id` and the view's context-filled params in `params`
   (spec §14.4). Decide it as you decide actions. A deny means the view is
   not read and not shown.
2. **`read_view`**, only after an allow:

```json
{ "webhook_version": 1, "kind": "read_view", "session_id": "s_9f2…",
  "view_id": "record.detail", "params": { "recordId": "r_77" },
  "principal": <verbatim echo> }
```

Return `{"outcome": "data", "data": <any JSON>}` or
`{"outcome": "rejected", "reason": "…"}`. Compute `data` side-effect-free and
under the principal's own data-access rules, as you compute a dry-run
preview: the model is shown what this user may see, nothing more. Shape it
for a reader that is a language model: the fields a person would use, no
record IDs. Return `404` for a view ID you do not know.

Every failure fails closed. A refusal, a non-200 status, a timeout or a
malformed body means the view is not shown; the turn goes on without it.
The call is never retried. The `reason` of a refusal goes to the service's
logs only; the model never sees it. `401`/`403`/`404`/`400` are logged at
error level as misconfiguration. The service also does not show data over
its size bound (`[agent] max_view_bytes`, default 16384 bytes of compact
JSON); it never truncates.

Configure one read route per view, or one wildcard for all of them. The
service refuses to start when a view of the registry has no read route, or
when a `[views."<id>"]` entry names no view of the registry:

```toml
[views."*"]                            # {view} substituted per view ID
read = "POST /internal/cleverhans/read_view"

[views."record.detail"]                # an explicit entry wins
read = "POST /internal/cleverhans/views/record-detail"
```

The two host vectors for views (`read_view_returns_data`,
`read_view_rejects`) are optional, like the `build_slots` one: a host
without views answers `404` and `host-check` reports SKIP. They use the
semantics of the `notes-views` fixture; run `cleverhans mock-host --fixture
spec/vectors/fixtures/notes-views.json` to see a host that passes them.

The service has no mandate seam (spec §9.8): authorization alone decides
which views and actions the agent may use. Narrow what the agent may do in
your `authorize` endpoint if you need that.

### Optional: verify payload signatures

Set `signing_key_env` in the service config and every delivery carries
`X-CleverHans-Signature: t=<unix>,v1=<hex>` — HMAC-SHA256 over
`"<t>." + raw body bytes` (spec §14.2). Verifying it buys you payload
integrity past TLS termination, a bounded replay window, and a credential
that never travels the wire. Verify against the **raw** request bytes,
before any JSON parsing:

```js
import crypto from "node:crypto";

function verifySignature(header, rawBody, key, skewSeconds = 300) {
  const parts = Object.fromEntries(header.split(",").map(p => p.split("=")));
  if (Math.abs(Date.now() / 1000 - Number(parts.t)) > skewSeconds) return false;
  const expected = crypto.createHmac("sha256", key)
    .update(`${parts.t}.`).update(rawBody).digest();
  const got = Buffer.from(parts.v1, "hex");
  return got.length === expected.length && crypto.timingSafeEqual(got, expected);
}
```

Known-answer check for your implementation: key `test-signing-key`,
t `1700000000`, body `{"kind":"execute","params":{}}` →
`v1=54043b28f3ce9c05dd923645ca289ac7cee7910b87042a03b29677cef8ffdf50`.
Hosts that require signatures: run `cleverhans host-check … --signing-key $K`
and `cleverhans mock-host --signing-key $K` behaves like you should.

## 2. Check your host

```sh
cleverhans host-check --base-url https://your-app --secret $SECRET
```

Replays the conformance vectors from `spec/vectors/webhook/host/` — auth
discipline, version rejection, idempotent replay, the §14 body shapes. The
vectors of optional endpoints (`build_slots`, `read_view`) report SKIP when
your host answers `404`.
Green means serve-compatible. To test *your* integration code against a
known-good counterpart first: `cleverhans mock-host` runs the reference
host with the `co-buyer` demo fixture — or with your own registry via
`--fixture my-fixture.json` (registry + scripted seams, the
`spec/vectors/README.md` fixture format).

For a full end-to-end playground of the service itself — real stateful
backend, real model, the React click-around UI — pair it with the demo
host; the recipe is at the top of
[`crates/cleverhans-demo/serve.cleverhans.toml`](../crates/cleverhans-demo/serve.cleverhans.toml):

```sh
cargo run -p cleverhans-demo -- host                       # stateful doc store behind the §14 webhooks
CLEVERHANS_UPSTREAM_SECRET=dev-secret ANTHROPIC_API_KEY=... \
  cargo run -p cleverhans-serve --bin cleverhans -- serve \
    --registry crates/cleverhans-demo/registry.json \
    --config crates/cleverhans-demo/serve.cleverhans.toml
pnpm --filter @cleverhans/playground dev                   # connects to 8787 unchanged
```

The playground's `GET /documents` is proxied by its dev server to whichever
demo backend answers — the in-process demo on 8787, or the webhook host on
8791 in this topology — so the doc list needs no per-topology env var
(`DOCS_ORIGIN` overrides it).

## 3. Declare your actions and run the service

`registry.json` is the same spec §4 document every CleverHans host uses.
`cleverhans.toml` maps it onto your endpoints — a full annotated example is
[`crates/cleverhans-serve/example.cleverhans.toml`](../crates/cleverhans-serve/example.cleverhans.toml):

```toml
[upstream]
base_url = "http://localhost:3000"
secret_env = "CLEVERHANS_UPSTREAM_SECRET"

[auth]
verify = "POST /internal/cleverhans/verify-session"

[authz]
endpoint = "POST /internal/cleverhans/authorize"

[llm]
provider = "anthropic"                 # or ollama (zero egress), openai (vLLM & co.), or scripted (CI)

[actions."*"]                          # {action} substituted per action ID
execute = "POST /internal/cleverhans/{action}/execute"
dry_run = "POST /internal/cleverhans/{action}/dry-run"

[actions."record.archive".slots]       # app-authored proposal card text (§9.7)
title = { const = "Archive record" }
summary = { preview = "summary" }

[views."*"]                            # only if the registry declares views (§14.10)
read = "POST /internal/cleverhans/read_view"
```

```sh
CLEVERHANS_UPSTREAM_SECRET=... ANTHROPIC_API_KEY=... \
  cleverhans serve --registry registry.json --config cleverhans.toml
```

The service refuses to start on a misconfiguration: a plaintext non-loopback
upstream, a missing secret, an action without an execute route, a mutating
action without a dry-run route, an uncovered required slot, a view without a
read route, or an `[actions]` or `[views]` entry that matches nothing in the
registry — each error names the fix.

## 4. Point the frontend at it

```tsx
const session = new AgentSession(
  createWebSocketTransport("wss://your-app/agent"),   // proxy to the service,
  { context: { route: "/records", selected_record_id: null } },
);
```

Nothing else changes — `@cleverhans/react` and `@cleverhans/ui` speak the
same envelope to the service that they speak to an in-process host. The
service selects the subprotocol `cleverhans.v0.1` when the frontend offers it
(it does whenever you pass `protocols`); to hand a token carried that way to
`verify_session`, add `sec-websocket-protocol` to `[auth] forward_headers`.

## Telemetry (OTEL metrics)

Off by default; enable with an OTLP endpoint (config or the standard env):

```toml
[telemetry]
otlp_endpoint = "http://localhost:4318"   # or OTEL_EXPORTER_OTLP_ENDPOINT
service_name = "cleverhans"               # default
export_interval_ms = 10000                # default
```

Metrics pushed via OTLP http/protobuf (Prometheus users: scrape through a
collector). Quick local look:
`docker run -p 4318:4318 otel/opentelemetry-collector` with the debug
exporter, point `otlp_endpoint` at it.

| Metric | Type | Attributes |
|---|---|---|
| `cleverhans.proposals` | counter | `state` (validated/invalid/executed/failed/expired/rejected), `action_id` |
| `cleverhans.webhook.deliveries` | counter | `endpoint` (verify_session/authorize/dry_run/execute/build_slots/read_view), `outcome` (ok/status_4xx/status_5xx/status_other/unreachable) |
| `cleverhans.webhook.delivery.duration` | histogram (ms) | `endpoint` |
| `cleverhans.webhook.execute.retries` | counter | `action_id` |
| `cleverhans.sessions.active` | up-down counter | — |
| `cleverhans.sessions.duration` | histogram (ms) | — |
| `cleverhans.llm.requests` | counter | `outcome` |
| `cleverhans.llm.duration` | histogram (ms) | — |

`cleverhans.proposals` counts *accepted* lifecycle transitions, so it
mirrors the §7 state machine rather than attempted edges. The session
metrics count envelope sessions on either transport (WebSocket and gRPC),
and close on task drop, so the active gauge cannot drift upward.

`RUST_LOG` does **not** gate any of this: the log filter is attached to the
log layer alone, so turning logging down — or scoping it to a crate — keeps
the instruments recording.

Under the hood the framework crates emit the same signals as structured
`tracing` events under `cleverhans::telemetry::*` targets — in-process
(Rust/Node/Python) integrators get them in their logs with no OTEL
involved, and can convert them with their own subscriber if they want
metrics without serve. The targets and their fields are documented in
`cleverhans_core::telemetry`.

## Security posture (spec §12.11–12.14)

- The webhook endpoints are **execution surface**: never expose them to end
  users or the public internet unauthenticated.
- `read_view` sends app data to the model provider. Every read is
  authorized first, and nothing about a failed or refused read reaches the
  model (spec §12.16).
- The user's credentials cross the wire exactly once, to `verify_session`;
  after that the principal travels **as data**, never as a credential. A
  host that wants per-call verification makes its principal a signed token
  and re-verifies it — the wire shape is identical.
- A `failed` proposal after a delivery failure means *outcome unknown*, not
  *didn't happen*. Your idempotency key is what resolves that ambiguity
  safely.
