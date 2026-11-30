# Conformance vectors

Language-neutral test vectors for the CleverHans protocol (`spec/SPEC.md`).
Each vector scripts every nondeterministic seam — LLM output, authorization,
handlers, dry-run previews, slot content — as pure data, feeds client
envelope events in, and asserts the outbound server events. An
implementation that passes every vector exhibits the normative behavior the
referenced spec sections require.

Runners in this repo: `crates/cleverhans-conformance` (agent + binding
layers, Rust reference implementation) and
`typescript/cleverhans-react/test/conformance.test.ts` (client layer).
Third-party implementations and FFI bindings are expected to run the same
files. See [Runner support](#runner-support) for what each runner checks.

## Layout

```
fixtures/          registry fixtures: a spec §4 registry document + seam scripts
cases/             agent- and binding-layer vectors (server-side behavior)
client/            client-layer vectors (frontend session semantics)
webhook/service/   webhook-service vectors: a §10.2 agent service against a scripted host
webhook/host/      webhook-host vectors: request/response pairs a §14 host must satisfy
```

A vector's `name` must equal its file stem.

## Fixtures

```jsonc
{
  "name": "co-buyer",
  "registry": { /* exactly the spec §4 declarative registry document */ },
  "scripts": {
    "<action_id>": {
      "handler":  {"return": <json>} | {"fail": "<msg>"},
      "dry_run":  {"preview": <DryRunPreview>} | {"fail": "<msg>"}
                  | {"sequence": [<behavior>...], "then": <behavior>},
      "slots":    { "<slot>": {"const": <json>} | {"param": "<name>"}
                             | {"preview": "summary"} }
    }
  },
  "views": {                                   // optional
    "<view_id>": {
      "read": {"return": <json>} | {"fail": "<msg>"}
              | {"sequence": [<behavior>...], "then": <behavior>}
    }
  }
}
```

Seam scripts live beside — not inside — the registry document: the document
rejects unknown fields by design. Every action must have a script entry,
and every view of the registry (spec §4.4) must have a `views` entry; an
entry for an ID that is not a view is an authoring error. `read` is the
view reader (spec §9.9): `return` is the data it computes, `fail` a reader
error (the view is not shown). `sequence` forms are indexed by call count
(propose-time, confirm-time, …; for a reader, the first read, the second
read, …), falling back to `then`. Call counts run over the whole vector.

Fixtures: `co-buyer` (actions only), `notes` (actions and suggestion
points, no views), `notes-views` (views, and suggestion points that read
them; also the fixture of the webhook vectors for `read_view`).

## Agent/binding vectors (`cases/`)

Common fields: `name`, `description`, `spec` (section refs), `layer`
(`"agent"` | `"binding"`), `fixture`, `llm`, `authz`, optional `executions`,
`view_reads`, `expect_llm`, `keep_deltas`, `ignore_types`, `bindings`.

- `llm` — one array of items per LLM invocation, in order:
  `{"text": "..."}` or `{"tool_call": {"name": "...", "arguments": {...}}}`.
  Script exhaustion is a vector-authoring error the runner must surface
  loudly, not a decline: the vector fails, even when the implementation
  turned the failed call into an event the `expect` list accepts (a
  suggestion request reports a provider failure as `failed`). Turns left
  unconsumed are allowed; a vector can script a turn a correct
  implementation never asks for. Runners configure the agent with a bound
  of two validation retries per turn or suggestion request (spec §5), so a
  turn makes at most three model calls.
- `authz` — `{"default": "allow" | {"deny": "<reason>"}}` or
  `{"sequence": [...], "then": ...}` indexed by call count. The sequence form
  scripts propose-allow/confirm-deny for §7.3 revalidation vectors.
- `executions` — the exact ordered list of handler invocations
  (`{"action_id", "params"}`) the vector must cause. `[]` asserts nothing
  executed — this is how §12.3 ("a proposal MUST NOT execute anything") and
  §12.8 (stale confirm) are asserted negatively. Every value-point vector
  asserts `[]`: a suggested value is not applied (§12.18).
- `view_reads` — the exact ordered list of view-reader invocations
  (`{"view_id", "params"}`, params exactly as the reader received them).
  `[]` asserts nothing was read. This is how "a denied view is not read"
  and "a named ID that is not a registered view is not read" (§4.4) are
  asserted.
- `expect_llm` — what the model was shown: one entry per model
  invocation, in order, and the count must match the invocations exactly
  (`[]` asserts no model call). Each entry is an object with optional
  fields, all checked against that invocation's request (its messages,
  each a role and a text content, and its tool list):
  - `tools` — the exact set of tool names offered, in any order.
  - `shown` — each string occurs in the content of at least one message
    whose role is not `system`, and in no `system` message. This is how
    "view data is shown apart from the system instructions" (§4.4) is
    asserted.
  - `not_shown` — each string occurs in no message.

  `{}` asserts only that the invocation happened. Matching is plain,
  case-sensitive substring search over message text. Choose strings that
  survive JSON string encoding unchanged (letters, digits, spaces), since
  view data reaches the model as JSON. Do not use strings that also occur
  in the implementation's own instructions or context summary.

**Agent layer** drives envelope events through the implementation's
per-event handler. `steps` alternate:

- `{"send": <ClientEvent>}` — may contain `{"$ref": "NAME"}`, substituted
  with bound values before sending (vectors stay independent of
  implementation ID formats).
- `{"expect": [<matcher>...]}` — the server events emitted since the last
  `send`, after normalization.

**Binding layer** drives raw text frames through the JSON-frame session
loop (init-first ordering, malformed-frame handling, unknown message types,
the end of a session after a non-recoverable error — spec §6.1, §6.3, §11,
§13). `frames` entries are `{"json": <object>}` (runner serializes) or
`{"raw": "<verbatim>"}`; a message the schemas do not describe, such as one
of an unknown type, goes in `raw`. `expect` matches the flat outbound event
list; `expect_close: true` asserts the session has ended by the last frame,
and `false` (the default) that it has not. Runners feed every frame, also
those after the session ended: an ended session answers none of them, which
the exact `expect` list checks.

Over the HTTP + NDJSON binding (spec §11), each frame is one request:

- While no session is open, a frame goes to `POST {base}/sessions`. A `201`
  opens the session and answers nothing. A `400` answers with its body, one
  `Error`. When that error is not recoverable (`init_required`,
  `unsupported_spec_version`) the session has ended before it opened; when
  it is (`malformed_event`) no session is open and the next frame goes to
  `POST {base}/sessions` again.
- Once the session is open, a frame goes to
  `POST {base}/sessions/{id}/events`. A `200` answers with its NDJSON lines,
  in order. A `404` answers nothing: the session has ended.
- A frame after the end is not sent (there is no session to send it to) and
  answers nothing.
- `expect_close` asks the binding: after the last frame, the runner sends a
  message of a type no binding knows to the events route. `200` with an
  empty body means the session is open, `404` that it has ended. A session
  that ended before it opened has ended.

A vector whose first frame is not an `Init` and expects it to be ignored
cannot map: the binding answers it `400` `init_required`, because a session
opens only with an `Init`. Such vectors carry `"bindings": {"http": "skip"}`
(today `unknown_type_before_init_ignored`).

## Webhook-service vectors (`webhook/service/`)

Test an agent service implementation of the §14 host webhook contract (the
`cleverhans serve` reference binary, or a third-party reimplementation). The
format extends the agent-layer case format:

- `service_config` — deployment config the runner applies to the service
  under test: `{"secret": "<service-secret>", "forward_headers": [..]?,
  "signing_key": "<hmac-key>"?, "build_slots": bool?}`. With `signing_key`
  set, the mock host REQUIRES a valid §14.2 signature on every delivery.
  With `build_slots` set, every action's slots come from the §14.9 endpoint
  instead of local declarative configuration.
- `host` — per-endpoint response scripts, keyed `verify_session` /
  `authorize` / `dry_run` / `execute` / `build_slots` / `read_view`. Each is
  an array indexed by call count (or `{"sequence": [...], "then": <entry>}`),
  entries: `{"respond": {"status": <int>, "body": <json>}}`,
  `{"timeout": true}`, or `{}` (this call gets the fixture-derived answer).
  An **unscripted endpoint defaults to fixture-derived behavior**: the
  runner's mock host serves the fixture's `scripts` block (`handler`
  `{"return": v}` → `{"outcome": "executed", "result": v}`, `{"fail": m}` →
  `{"outcome": "rejected", "reason": m}`; `dry_run` likewise), `read_view`
  serves the fixture's `views` block (`{"return": v}` →
  `{"outcome": "data", "data": v}`, `{"fail": m}` →
  `{"outcome": "rejected", "reason": m}`, a view without a script → `404`),
  `authorize` defaults to allow, `verify_session` to
  `200 {"principal": {"user_id": "vector-user"}}`. Call counts for
  `dry_run` and `read_view` run per action and per view, as in the agent
  layer.
- `steps` — as the agent layer, plus stream establishment:
  `{"connect": {"headers": {...}?}}` attempts establishment with those
  client headers; `{"expect_connect": {"status": <int>}}` asserts the
  result (101 = established; otherwise the §14.3 refusal status).
- `expect_deliveries` — the exact ordered list of webhook calls the host
  received. Each entry: `{"endpoint", "headers"?, "body"?}` matched with
  the standard semantics (subset objects, directives). Header keys are
  lowercased. This is how §12.12/§12.13/§12.14 are asserted on the wire.
- `expect_llm` — optional, as in the agent layer: what the model was shown.
  This is how "nothing about a failed or refused read reaches the model"
  (§14.10) is asserted.

A service whose registry declares views reads each of them over `read_view`
(§14.10), after an `authorize` call with the view's ID in `action_id`
(§14.4); the `read_view_*` vectors assert both calls and what reaches the
model.

## Webhook-host vectors (`webhook/host/`)

Test a host implementation of the §14 endpoints — the third-party
conformance story for any backend language (replayed by
`cleverhans host-check`). The host is seeded with the semantics of the
named fixture. `requests` is an ordered list:

- `{"endpoint", "auth": "valid" | "invalid" | "none", "webhook_version"?,
   "body", "expect": {"status", "body"?}}`
- A vector may set top-level `"optional": true` (endpoints a host MAY
  implement, e.g. §14.9 `build_slots`, or needs only with views, §14.10
  `read_view`): if any request in it gets a `404`, the runner reports SKIP
  instead of FAIL — hosts without the endpoint stay conformant. The
  `read_view` vectors use the `notes-views` fixture; a host that implements
  `read_view` for its own views answers `404` for a view ID it does not
  know, and gets SKIP.
- `auth` selects the `Authorization` bearer: the configured secret, a wrong
  value, or absent. `webhook_version` overrides the
  `X-CleverHans-Webhook-Version` header (default 1).
- `expect.status` is an integer or `{"$in": [..]}`; `expect.body` uses the
  standard matching semantics. `$bind`/`$ref` carry values across requests
  (e.g. the idempotent-replay vector binds the first execute response body
  and requires the replay to `$ref` it exactly).

## Client vectors (`client/`)

Drive a client session implementation over an in-memory transport. `steps`:

- `{"client": {"send_message" | "update_context" | "confirm" | "reject"
  | "request_suggestion": ...}}` — `request_suggestion` takes a suggestion
  point ID; the session generates the `request_id` itself.
- `{"server": <ServerEvent>}` — emitted through the transport. It may hold
  `{"$ref": "NAME"}`, substituted with the bound value before emitting, so
  a server event can echo an ID the client generated (bind the
  `request_id` of the sent `request_suggestion` with `assert_sent`).
- `{"assert": {...}}` — subset match against the session's visible state:
  - `busy`, `pending_count`, `transcript` (`role`/`text`), `last_error`;
  - `proposals`: `proposal_id`, `state`, `working`, `reason`, `result`,
    `request_id` (null for a chat proposal) and `turn` (the index in
    `transcript` of the user turn the proposal is anchored to, or null);
  - `suggestions`: one entry per suggestion request the session tracks, in
    request order: `request_id`, `suggestion_id`, `status` (`pending`,
    `suggested`, `none` or `failed`; an unknown wire status reads `none`),
    `value` and `note` (absent when the result had none), `proposal_ids`
    (the proposals that arrived with the `request_id`, in arrival order);
  - `suggesting`: true while any suggestion request is `pending`. It is the
    suggestions' own signal; `busy` belongs to the chat.
- `{"assert_sent": {...}}` / `{"assert_sent_first": {...}}` — subset match
  against the last / first client event the session put on the wire.

A runner turns off client-side timeouts (such as a guard that ends a
pending suggestion), so that only scripted events change state.

## Matching semantics (normative for runners)

1. **Delta normalization (default on):** `chat_message` events with
   `done: false` are dropped from the actual stream before matching — spec
   §6.3 guarantees a client that ignores every delta stays correct, so
   vectors assert only `done: true` messages. `"keep_deltas": true` opts
   out.
2. `ignore_types` filters listed event types out entirely before matching.
3. After normalization, expected lists match actual lists **exactly in
   count and order** (per-direction ordering is normative, §11).
4. **Objects match by subset:** every expected key must exist and match;
   extra actual keys are allowed (additive envelope evolution, §13).
5. **Arrays match element-wise with exact length.**
6. Directives — an object with a single `$`-prefixed key:
   - `{"$bind": "NAME"}` matches any value and captures it (opaque IDs).
   - `{"$ref": "NAME"}` must equal the previously bound value; also legal
     inside `send` payloads, where it is substituted before sending.
   - `{"$exact": <value>}` requires exact deep equality (closes subset
     matching where an invariant demands it, e.g. §7.1's "no unknown
     params").
   - `{"$keys": [..]}` asserts an object's exact key set without pinning
     values. Also legal *beside* sibling field matchers inside a subset
     object, pinning the key set while the siblings match values.
   - `{"$absent": true}` requires the field to be missing or `null`.
   - `{"$differs": "NAME"}` matches any value that is NOT equal to the
     previously bound value (webhook layers: retry delivery IDs).
   - `{"$in": [..]}` matches any listed value (webhook-host layer: status
     sets like `[401, 403]`).
7. **Never assert implementation-authored prose** (decline messages,
   summaries) unless the text came verbatim from the vector's own `llm`
   script — matchers for conversational declines assert only
   `{"type": "chat_message", "done": true}`.

## Runner support

| Runner | Fixtures with views | `expect_llm` and script exhaustion | `view_reads` |
|---|---|---|---|
| Rust agent and binding layers (`crates/cleverhans-conformance/tests/conformance.rs`) | run | checked | checked |
| Rust binding layer over HTTP + NDJSON (`crates/cleverhans-http/tests/conformance.rs`) | run | checked | checked |
| Rust webhook re-run (`tests/webhook_conformance.rs`, agent layer through the §14 seams) | run, views read over `read_view` (§14.10) | checked | checked, from the `read_view` calls the mock host answered |
| Node (`typescript/cleverhans-node/__test__/conformance.spec.ts`) | run | checked | checked |
| Python (`python/cleverhans-hitl/tests/test_conformance.py`) | run | checked | checked |

The Node and Python runners pass view readers and the model to the binding
as host callbacks. The runner scripts the model in the host language, so it
records every request for `expect_llm` and sees script exhaustion.

## Per-binding directives

`"bindings": {"grpc": "skip"}` marks vectors a binding adapter cannot run
faithfully (e.g. raw-frame vectors, or params relying on integers above
2^53, which the protobuf `Struct` encoding cannot carry losslessly).
`"http": "skip"` does the same for the HTTP + NDJSON binding (see the
binding layer above). Unlisted bindings run the vector.
