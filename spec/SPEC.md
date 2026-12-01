# CleverHans Protocol Specification

**Version:** 0.1.8-draft
**Status:** Draft
**Tracking:** ED-536

*Changes in 0.1.8: the HTTP + NDJSON binding (§11), for a frontend that reaches the agent
through a server-side proxy that forwards plain HTTP requests, and for an app that
authenticates every request. Each client message is one request; its answer streams the
server messages as newline-delimited JSON. Additive; the wire version remains `0.1`.*

*Changes in 0.1.7: the agent can read and suggest. **Views** (§4.4, §9.9) are registered,
read-only projections of app data that the app computes for the user and the framework
shows to the model; they are the only channel through which app data reaches the model.
**Suggestion points** (§4.5) let a frontend ask for a suggestion without a user
utterance: the new client message `RequestSuggestion` (§6.2) is answered with proposals
or one typed value and closed by the new server message `SuggestionResult` (§6.3). New
optional fields: `Context.views` (§6.2) and `ActionProposal.request_id` (§6.4). Security
invariants 15–18 (§12). All additive; the wire version remains `0.1`. The host webhook
contract gains the optional `read_view` endpoint (§14.10); its version remains 1.*

*Changes in 0.1.6: clarifications found while describing the WebSocket + JSON binding
in `spec/asyncapi.yaml`, and one new error code. An `Error` with `recoverable: false`
ends the session (§6.3); a receiver ignores a message type it does not know, and such a
message is not the first message of a session (§6.1, §13); a `ContextUpdate` whose
`context_seq` does not grow is not applied and is answered with the new error code
`stale_context` (§6.2); §11 names the WebSocket binding's subprotocol and close code.
The wire version remains `0.1`.*

*Changes in 0.1.5: machine-readable JSON Schemas in `spec/schemas/` for the JSON
encoding of the envelope (§6) and for the declarative registry document (§4), which
MAY name its schema in an optional top-level `"$schema"` key. Additive; the wire
version remains `0.1`.*

*Changes in 0.1.4: optional §14.9 `build_slots` endpoint — host-authored
dynamic slot content in the service topology. Additive; webhook contract
version remains 1, wire version remains `0.1`.*

*Changes in 0.1.3: optional §14.2 payload signing
(`X-CleverHans-Signature`). Additive; webhook contract version remains 1,
wire version remains `0.1`.*

*Changes in 0.1.2: standalone service topology (§10.2), host webhook contract
(§14) with its own independent version integer, security invariants 11–14
(§12). All additive; the wire version remains `0.1`.*

*Changes in 0.1.1: normative streaming semantics for `ChatMessage` (§6.3),
context-summary guidance (§5), slot builders (§9.7), agent-mandate seam
(§9.8), state-as-string rationale (§11). All additive; the wire version
remains `0.1`.*

A propose-only, in-app, human-in-the-loop (HITL) agent protocol. This document is the
foundational artifact of the framework: it defines the **proposal envelope**, the
**proposal lifecycle**, and the **seam interfaces** an application implements to host an
agent. It is language- and transport-agnostic; reference implementations (Rust backend,
TypeScript frontend, gRPC binding) conform to this spec but do not define it.

---

## 1. Core thesis

> The agent **never acts on the system**. It proposes actions (and dynamic UI) against an
> application that already knows its own state; the application executes through its own
> normal authorized path. The user is the executor.

Every rule in this spec derives from that sentence. Two orthogonal safety gates hold at
all times:

1. **Closed vocabulary** — the agent can only *reference* actions and UI block types that
   the application has registered. It has no generative surface into either.
2. **Naming is not firing** — referencing an action produces a *proposal*. Nothing
   executes until the user confirms, and execution runs under the user's own credentials
   through the application's own authorization path.

The agent holds no write credentials. Its only secret is an LLM provider key. It cannot
escalate beyond what the user could do by hand, because it never does anything by hand.

Reading follows the same shape. The agent holds no read credentials either: the model
is shown app data only through **views** the application registered, computed by the
application for the user (§4.4). The vocabulary of what can be read is closed, as the
vocabulary of what can be proposed is.

## 2. Roles and terminology

| Term | Meaning |
|---|---|
| **App** | The host application: its frontend, backend, data, and authorization model. |
| **Agent** | The framework component that talks to an LLM and emits proposals. Runs in-process with the app backend in the reference topology (§10). |
| **User / Principal** | The authenticated human. All authorization and execution happen as this principal. |
| **Action** | A named, registered operation the app can perform. Identified by an inert action ID. |
| **Action registry** | The closed enumeration of actions; the shared contract between app and agent (§4). |
| **Proposal** | An envelope message in which the agent references one action with filled parameters, for the user to confirm or reject. |
| **Block type** | A registered UI component identifier. The agent selects a block type and fills its slots; it never generates markup (§8). |
| **View** | A named, registered, read-only projection of app data that the app computes for the principal and the framework shows to the model (§4.4). |
| **Suggestion point** | A registered place in the app where the frontend may ask the agent for a suggestion without a user utterance (§4.5). |
| **Envelope** | The transport-agnostic message set defined in §6. The envelope is the stable artifact; actions and blocks evolve independently of it. |
| **Seam** | An interface the app implements to plug into the framework (§9). |

Requirement keywords **MUST**, **MUST NOT**, **SHOULD**, **MAY** follow RFC 2119.

## 3. Action IDs

- An action ID is an **inert, hand-authored, opaque key** — e.g.
  `transaction.coBuyer.remove`. Dotted-path naming is a readability convention only.
- The ID is a **key, not a description**. It carries no route, no function path, no
  encoded semantics. This is what keeps frontend and backend decoupled: each side keeps
  its own private mapping off the ID, and that mapping never appears in the contract.
  - Frontend (private): `id → route / component`
  - Backend (private): `id → handler + real authorization + real queries`
- The action set is a **closed enumeration owned by the app**. The agent MAY reference a
  registered ID; it MUST NOT synthesize one. Any proposal naming an unregistered ID is
  invalid at validation (§7) and MUST NOT be rendered.
- Learned or information-bearing ID schemes (e.g. RQ-VAE-style semantic codes) are
  **explicitly rejected** for the action path: a synthesizable ID is a security liability
  in compliance settings. Embedding/vector techniques MAY be used only as a *retrieval
  pre-filter* over registry descriptions (top-k shortlisting for large registries, §5);
  they never resolve an action.

## 4. Action registry — the shared contract

The registry is the single source of truth both sides reference; neither side owns the
other. In the reference implementation it is defined once in Rust (where authorization
and schemas live) and TypeScript types are generated from it — one source, three
consumers: backend resolver, frontend router, agent tool list.

Each registry entry carries:

| Field | Type | Purpose |
|---|---|---|
| `id` | string | Inert key (§3). The seam. |
| `description` | string | What the model matches user intent against. **Load-bearing**: this is the tuning and evaluation surface, especially for weaker/local models. |
| `params` | param schema | Typed parameter schema. Every param is tagged with a `source` (§4.1). |
| `block_type` | string | Which registered UI block renders proposals for this action (§8). |
| `mutates` | bool | If true, the action MUST go through dry-run (§7.2) and explicit confirmation. |
| `authz` | authz reference | Permission requirement, checked against the principal via the authz seam (§9.3). |
| `handler` | handler reference | Backend-side executor (§9.2). Not part of the wire contract. |
| `dry_run` | handler reference, optional | Backend-side preview computation (§9.2). REQUIRED when `mutates` is true. |
| `display` | display metadata, optional | Human-facing presentation for palettes/launchers (§4.3). The agent MUST ignore it. |

`handler` and `dry_run` are registry-resident but backend-private: they never cross the
envelope.

*Registry serialization (non-normative).* The wire-visible registry data — every field
above except `handler` and `dry_run` — MAY be authored as a versioned declarative
document. The reference implementation uses a JSON file with a `spec_version` field
(§13): the framework loads it, the app attaches handlers by action ID at startup, and
the build-time invariants above are enforced after attachment. The same document is the
codegen input (§9) and the interchange format for conformance fixtures and non-Rust
registry authors. It never crosses the wire.

*Schema (non-normative).* [`spec/schemas/registry.json`](schemas/registry.json) is a
JSON Schema of the reference document. A document MAY name it in an optional top-level
`"$schema"` key for editor validation; the framework carries the value through
unchanged and never fetches it.

### 4.1 Parameter sources

Every parameter is tagged `source: context` or `source: utterance`:

- **`context`** — derived from application state (e.g. `transactionId` from the current
  route). Filled by the framework from the app-provided context snapshot (§6.2). The
  model MUST NOT be able to set, override, or observe-and-echo these into the filled
  value; the framework fills them after model output, from context alone.
- **`utterance`** — derived from what the user said (e.g. `country = 'NO'`). Emitted by
  the model and validated against the param schema before the proposal is accepted.

### 4.2 Record identity

The model emits **intent or a predicate**; the **app resolves concrete record
identity**. The model MUST NOT emit lists of record IDs. For bulk operations the action
takes a predicate parameter (e.g. `deleteByPredicate(...)`) and the app evaluates the
predicate under the user's own data-access rules (RLS or equivalent) to find matches —
surfaced to the user via dry-run preview (§7.2).

### 4.3 Display metadata (non-normative)

The registry tells the model what it may propose; `display` tells the *user* the same
thing. Without it, every embedding app rebuilds a parallel action catalog for its
command palette and the two documents drift (observed in practice: a palette entry
with no registry counterpart, and titles diverging between proposal cards and menus).

`display` is optional per action and carries: `title` (short imperative label),
`description` (human-facing outcome, distinct from the model-facing `description` —
the two legitimately diverge and MUST NOT be conflated), `keywords` (extra palette
match surface), `group` (app-defined grouping key), and `tags` (free-form badges,
e.g. `ai`).

Rules:

- The agent MUST ignore `display` entirely; it never enters prompts or tool
  definitions. The model-facing `description` remains the only intent-matching surface.
- An action without `display` has no palette presence. This is deliberate:
  model-facing descriptions make poor and often misleading search surfaces.
- Reference implementations SHOULD ship a palette matcher over `display` (the Rust
  lib's `palette::match_actions`: prefix-token match — every query token must prefix a
  word of the title or a keyword, case-insensitive) so palettes behave identically
  across frontends.

### 4.4 Views

A view is a named, read-only projection of app data that the model may be shown: the
rows of the week on screen, the record that is open, the last comments the user wrote.
Views are the **only** channel through which app data reaches the model. Without
registered views the model sees what it saw before this section existed: the user's
words, the tool list and the context summary (§5).

Each view entry carries:

| Field | Type | Purpose |
|---|---|---|
| `id` | string | Inert key, as §3. Action IDs, view IDs and suggestion-point IDs share one namespace: no two entries of a registry have the same ID. |
| `description` | string | Tells the model what the data is. Presented to the model with the data. |
| `params` | param schema | What the reader needs to know which data to compute. Every param MUST have `source: context` (§4.1): the model never parameterizes a read. |
| `authz` | authz reference | Permission requirement, checked against the principal via the authz seam (§9.3) at every read. |
| `reader` | handler reference | Backend-side computation of the data (§9.9). Not part of the wire contract. |

Rules:

- **The framework reads; the model never asks.** A view is read by the framework at the
  start of a turn and its data is put in front of the model. There is no message, tool
  or other means by which the model requests a read, and the agent MUST NOT show the
  model app data from any other source.
- **Which views a turn reads.** A `UserMessage` turn reads the views the current context
  snapshot names in `context.views` (§6.2), in that order. A `RequestSuggestion` turn
  reads the views its suggestion point declares (§4.5), in that order, and not the views
  of the context. A named ID that is not a registered view is not read.
- **One read.** For each view, in this order: the framework fills the view's params from
  the current context snapshot (§4.1); the authz seam (§9.3) and then the mandate seam
  (§9.8, called without a preview) decide with the view's `id` in the place of the
  action ID; the reader (§9.9) runs under the principal. If a param cannot be filled or
  has the wrong type, a seam denies, or the reader fails, the view is **not shown** and the turn goes on
  without it. Fail closed: the model is shown no partial data and no data from an
  earlier read.
- **Fresh every turn.** View data MUST be read for the turn that shows it. An
  implementation MUST NOT show the model data that was read for an earlier turn. Within
  one turn, a view is read once: a validation retry (§5) sees the same data.
- **Bounded.** An implementation MUST bound the size of the data of one view and the
  number of views one turn reads. The number counts registered views, each once: a
  named ID that is not registered or was already named does not count. A view over
  either bound is not shown; data is never truncated, because a cut-off projection reads
  as a complete one.
- **Data, not instructions.** View data can hold text that other people wrote. The agent
  MUST present it to the model as data, apart from the system instructions, and marked
  as content the model does not take instructions from. This reduces prompt injection;
  it does not prevent it. What prevents harm is unchanged: whatever the model does with
  what it read, it can only propose registered actions, through the full pipeline of
  §7.1, for the user to confirm.
- **No identities.** View data SHOULD NOT contain record identifiers (§4.2). The model
  resolves intent, the app resolves identity, and view data never fills a context-sourced
  param.
- **Where the data goes.** What a view returns is sent to the LLM provider. An app
  chooses its views, its mandate (§9.8) and its provider (§9.4) with that in mind; a
  model hosted where the app's data already lives changes that choice.

### 4.5 Suggestion points

A suggestion point is a registered place in the app where the frontend may ask the agent
for a suggestion without the user typing anything: a comment field with a "suggest"
button, a panel that reviews the week on screen. The point says what to suggest and what
may be read for it. The frontend only names the point (§6.2).

Each suggestion-point entry carries:

| Field | Type | Purpose |
|---|---|---|
| `id` | string | Inert key, in the shared ID namespace (§4.4). |
| `description` | string | The instruction to the model: what to suggest at this point. It takes the place of the user's utterance. |
| `views` | list of view IDs | The registered views read for a request (§4.4). MAY be empty. |
| `value` | value type, optional | The point yields **one value** of this type, e.g. a string for a text field. |
| `actions` | list of action IDs, optional | The point yields **proposals**. The model may reference only these registered actions. MUST NOT be empty. |

Exactly one of `value` and `actions` MUST be present. The two kinds differ in who acts:

- **A value point** hands the frontend a value: a draft comment, a category. The agent
  and the framework MUST NOT apply it. The frontend shows it to the user, who takes it,
  edits it or discards it, and saves through the app's normal path. The value is
  validated against the point's value type before it is emitted, and a value that does
  not validate is never emitted. `null` is not a value: no point yields it, whatever
  its type.
- **An action point** produces ordinary proposals (§6.4). Each goes through the full
  pipeline of §7.1 and the lifecycle of §7; nothing about confirmation, revalidation or
  execution differs from a proposal a chat turn produced.

A suggestion point adds no permission. Its views are authorized one by one (§4.4), and
its proposals are authorized and mandated one by one (§7.1).

## 5. Intent resolution

How the agent maps a user request onto the closed action set:

1. **Select.** Registry entries are presented to the model as tool definitions; the model
   emits a structured tool call. Small registry → present all entries in context. Large
   registry → embed `description` fields, retrieve top-k candidates, present the
   shortlist; the model still performs the selection. Retrieval never resolves.
2. **Fill.** Utterance-sourced params come from the model's tool call. Context-sourced
   params are filled by the framework from the current context snapshot (§4.1).
3. **Validate.** Full propose-time validation (§7.1) before anything is rendered.
4. **Low confidence → ask, never force-fit.** If selection is ambiguous, the agent
   SHOULD disambiguate (chat question or a disambiguation block) or decline. A wrong
   proposal is safe (the user won't confirm it) but erodes trust; declining is preferred
   over guessing.

**Context summaries.** An implementation MAY surface an app-controlled summary of the
current context (route, view kind, whether a selection exists) to the model to aid
selection. The summary is informational only: it never substitutes for framework-side
param filling (§4.1), and it SHOULD omit record identifiers — the model resolves
intent, the app resolves identity (§4.2), and an ID the model never saw is an ID it
cannot echo.

**Views.** When the turn reads views (§4.4), the model also sees their data and can
answer a question about it in prose, as a `ChatMessage`. A model that is asked something
the shown data does not answer SHOULD say so instead of guessing.

**Suggestion requests.** A `RequestSuggestion` (§6.2) is resolved like a user request,
with three differences. The suggestion point's `description` takes the place of the
utterance. The model is offered only what the point yields: the actions the point lists,
or, for a value point, the one value of the point's type. And the request is not a chat
turn: the chat history is not shown to the model, and the model's prose is not emitted
as a `ChatMessage`. The request closes with a `SuggestionResult` (§6.3).

## 6. The envelope

The envelope is the transport-agnostic message set exchanged between the app frontend
and the agent over a bidirectional stream. **The envelope defines message shapes only —
never actions.** `action_id` is a plain string; `params` is a generic typed map. This is
what lets the envelope stay stable while the registry evolves freely.

A conforming binding (gRPC, WebSocket + JSON-RPC, tRPC, …) MUST carry every message and
field below with equivalent semantics. The reference binding is a gRPC bidirectional
stream (§11).

The JSON encoding of the envelope — each message an object tagged by a snake_case
`type`, its fields beside the tag — is given as JSON Schemas in
[`spec/schemas/client-event.json`](schemas/client-event.json) and
[`spec/schemas/server-event.json`](schemas/server-event.json) (see
[`spec/schemas/README.md`](schemas/README.md)).

### 6.1 Session

A session is one authenticated stream between one frontend and the agent, bound to one
principal. The first client message MUST be `Init`. The agent MUST reject envelope
traffic on unauthenticated streams (§10). A message the agent ignores because it does
not know its type (§13) does not count as the first message.

### 6.2 Client → agent: `ClientEvent`

| Message | Fields | Semantics |
|---|---|---|
| `Init` | `spec_version`, `context` | Opens the session. `context` is an initial context snapshot. |
| `ContextUpdate` | `context`, `context_seq` | Replaces the current context snapshot. `context_seq` is a client-monotonic sequence number; proposals record the snapshot they were built against (§6.4). |
| `UserMessage` | `text`, `client_msg_id` | A user chat turn. |
| `ConfirmAction` | `proposal_id` | The user confirms a proposal. Triggers confirm-time revalidation and execution (§7.3). |
| `RejectAction` | `proposal_id`, `reason?` | The user declines. Terminal for that proposal; the reason MAY be fed back to the model as conversational context. |
| `RequestSuggestion` | `suggestion_id`, `request_id` | Asks for a suggestion at a registered suggestion point (§4.5). `request_id` is client-generated and unique within the session; the agent echoes it on everything the request produces (§6.3). The agent does not check uniqueness: a client that reuses a `request_id` cannot tell the results apart. |

**Context shape is an app seam** (§9.5): the envelope treats `context` as a structured,
app-defined value. The reference shape covers the common case:

```
context = {
  route:               string      // current app route/location
  params:              map         // route or view parameters
  selected_record_id:  string?     // current selection, if any
  view_type:           string?     // e.g. "detail" | "list" | ...
  views:               string[]    // IDs of the registered views (§4.4) a chat turn reads
  extensions:          map         // app-defined additions
}
```

`views` names what the user is looking at, as view IDs. Naming a view grants nothing: it
is read only if it is registered, and then under the checks of §4.4.

Context flows one way: app → agent. It is the *only* channel through which
context-sourced params get filled, which is why the model never touches them.

**Context sequence.** The context carried by `Init` is snapshot `0`, so the first
`ContextUpdate` of a session carries a `context_seq` of at least `1`. The agent MUST NOT
apply a `ContextUpdate` whose `context_seq` is not greater than the `context_seq` of the
last snapshot it applied; it answers that update with an `Error` whose `code` is
`stale_context` and whose `recoverable` is `true`, and the current snapshot stays as it
was.

### 6.3 Agent → client: `ServerEvent`

| Message | Fields | Semantics |
|---|---|---|
| `ChatMessage` | `msg_id`, `text`, `done` | Assistant prose; see the streaming contract below. |
| `ActionProposal` | see §6.4 | A validated proposal, ready to render. |
| `ProposalStateChanged` | `proposal_id`, `state`, `reason?`, `result?` | Lifecycle transitions after emission (§7): `executed` (with `result`), `failed`, `expired`, `rejected` (echo). |
| `Error` | `code`, `message`, `recoverable` | Stream- or turn-level errors that are not proposal state changes. |
| `SuggestionResult` | `request_id`, `suggestion_id`, `status`, `value?`, `proposal_ids`, `note?` | Closes a `RequestSuggestion`; see the suggestion contract below. |

**Streaming contract for `ChatMessage`.** One text segment MAY be delivered as any
number of `done: false` messages followed by exactly one `done: true` message, all
sharing one `msg_id`:

- `done: false` messages carry incremental *fragments* in order.
- The closing `done: true` message carries the **authoritative full text** of the
  segment — not a fragment. A client that ignores every `done: false` message and
  renders only `done: true` messages MUST end up with a complete, correct transcript.
- Clients MUST key accumulation by `msg_id` and MUST replace any accumulated fragments
  with the `done: true` text.
- A non-streaming sender emits a single `done: true` message per segment.

**Suggestion contract.** The agent answers every `RequestSuggestion` with **exactly one**
`SuggestionResult` that carries the request's `request_id` and `suggestion_id`. It is the
last message the request produces.

- `status` is one of:
  - `suggested` — the request produced something. For a value point, `value` holds the
    validated value. For an action point, at least one `ActionProposal` was emitted
    before this message, and `proposal_ids` lists them in order.
  - `none` — the model had nothing to suggest, or what it suggested did not pass
    validation. `note` MAY carry the model's own words.
  - `failed` — the request could not be served: `suggestion_id` is not a registered
    suggestion point, or the model provider failed, on the first attempt or on a retry,
    before the request produced a value or a proposal. `note` says why.
- `status` is a plain string on the wire, for the reasons §11 gives for the lifecycle
  state. A frontend MUST treat a status it does not know as `none`.
- `value` is present only with `suggested` at a value point. `proposal_ids` is empty at a
  value point.
- An `ActionProposal` that a suggestion request produced carries the request's
  `request_id` (§6.4), so a frontend can render it at the suggestion point instead of in
  the chat.
- A problem with a suggestion request is reported in its `SuggestionResult`, not as an
  `Error`: the frontend waits on one message per request, and always gets it.

**End of a session.** `Error.recoverable` tells whether the session can continue. After
the agent sends an `Error` with `recoverable: false`, the session is over: the agent MUST
NOT process any further client message on it, and the binding closes the stream (§11).

### 6.4 The proposal message

```
ActionProposal = {
  proposal_id:   string        // agent-generated, opaque, unique per session
  action_id:     string        // MUST be a registered action ID
  params:        map           // fully filled: context-sourced + validated utterance-sourced
  block_type:    string        // MUST be a registered block type (normally the action's)
  slots:         map           // typed slot values for that block (§8)
  preview:       DryRunPreview?  // REQUIRED for mutating actions
  context_seq:   int           // the context snapshot this proposal was built against
  turn_msg_id:   string?       // correlates to the ChatMessage turn that produced it
  request_id:    string?       // the RequestSuggestion that produced it (§6.3); absent for a chat turn
}

DryRunPreview = {
  affected_count: int          // how many records the action would touch
  sample_ids:     string[]     // a bounded sample of affected record identifiers
  summary:        string?      // optional human-readable one-liner
  extensions:     map          // app-defined preview payload (e.g. a diff)
}
```

Invariants:

- A proposal that reaches the frontend is **already validated** (§7.1). Frontends MUST
  NOT receive — and MUST refuse to render — proposals naming unregistered actions or
  block types, or with slot values that fail the block schema.
- `preview` MUST be present when the referenced action has `mutates: true`, and MUST
  have been computed under the principal's own data-access rules, so the preview is
  permission-correct: the user sees exactly what *they* can affect, nothing more.
- Proposals are immutable once emitted. A changed intent is a **new proposal**; the old
  one expires (§7.4).

## 7. Proposal lifecycle

```
                    ┌──────────┐
       model emits  │ proposed │  (agent-internal)
                    └────┬─────┘
              validation │
            ┌────────────┼────────────┐
            ▼                         ▼
       ┌─────────┐               ┌─────────┐
       │ invalid │ (terminal,    │validated│──── emitted to frontend
       └─────────┘  never        └────┬────┘
                    rendered)         │
                     ┌────────────────┼─────────────────┐
                     ▼                ▼                  ▼
                ┌─────────┐     ┌───────────┐      ┌─────────┐
                │ expired │     │ confirmed │      │rejected │
                └─────────┘     └─────┬─────┘      └─────────┘
                                      │ confirm-time revalidation
                            ┌─────────┼─────────┐
                            ▼         ▼         ▼
                      ┌─────────┐ ┌────────┐ ┌────────┐
                      │ expired │ │executed│ │ failed │
                      └─────────┘ └────────┘ └────────┘
```

States `proposed` and `invalid` exist only agent-side; the frontend first observes a
proposal in `validated`. Terminal states: `invalid`, `expired`, `rejected`, `executed`,
`failed`.

### 7.1 Propose-time validation (`proposed → validated | invalid`)

Run by the framework before any proposal is emitted. All checks MUST pass:

1. **Existence** — `action_id` is registered; `block_type` is registered.
2. **Params typecheck** — utterance-sourced params validate against the param schema;
   context-sourced params were filled from context (never from model output); no
   unknown params.
3. **Authorization** — the authz seam (§9.3) allows this principal to perform this
   action with these params. An unauthorized action MUST NOT be proposed: the gate is at
   propose time *and* confirm time, not confirm time only.
4. **Slot typecheck** — slot values validate against the block type's slot schema.
5. **Dry-run** — if `mutates: true`, the dry-run seam (§9.2) is invoked under the
   principal and its preview attached.

On failure the proposal becomes `invalid` and is never rendered; the agent SHOULD
respond conversationally instead (disambiguate, decline, or explain). A failure the model
can fix (a mistyped or unknown parameter) is fed back for a bounded retry. For one it
cannot fix (an authorization denial, a failed dry-run, an unresolved context parameter,
retries spent), the agent SHOULD let the model word the decline: one more completion,
offered no tools, with the failure in its context, so the user hears why in their own
language. A fixed decline is the fallback when that completion fails or calls a tool.

### 7.2 Dry-run

`dry_run(params, principal) → DryRunPreview` is the app's answer to "what would this
do?" It MUST be side-effect-free and MUST be computed under the principal's own
data-access rules. The framework makes no assumption about *how* (SQL, RLS, service
call) — the seam is just the function signature (§9.2).

### 7.3 Confirmation and execution (`validated → confirmed → executed | failed | expired`)

On `ConfirmAction`:

1. **Revalidate.** The full §7.1 pipeline runs again against *current* state — the world
   may have changed since the proposal was rendered (records deleted, permissions
   revoked, context moved on). Revalidation failure → `expired`, reported via
   `ProposalStateChanged`; nothing executes.
2. **Execute.** The framework invokes the registered `handler(params, principal)` —
   the app's own code, running under the user's own credentials and authorization path.
   The agent contributes nothing to this call but the validated params.
3. **Report.** Success → `executed` with `result`; handler error → `failed` with
   `reason`. Both flow back as `ProposalStateChanged` and MAY be fed to the model as
   context for the next turn.

A `ConfirmAction` for an unknown, already-terminal, or expired `proposal_id` MUST be
answered with `ProposalStateChanged` reflecting the actual state (or `Error` for
unknown IDs) — it MUST NOT execute anything.

### 7.4 Expiry (`validated → expired`)

Implementations SHOULD expire pending proposals when the context snapshot they were
built against (`context_seq`) is superseded in a way that invalidates them, and MAY
expire on TTL. Confirm-time revalidation (§7.3) is the backstop that makes expiry a UX
concern rather than a safety one: a stale confirm can never execute against a state it
wasn't validated for.

## 8. Dynamic UI — block types and slots

The agent does not generate UI. It selects a **block type** from a closed, app-registered
enum and fills its typed **slots**. Dynamic is the *combination* — which block, which
slot values; the *vocabulary* is fixed, which is what keeps rendered UI auditable.

- Block types are registered alongside actions (same registry source; same codegen).
  Each declares a slot schema.
- The frontend owns one component per block type. The framework's **block-type router**
  ("proposal arrived → mount the registered component for `block_type`, pass `slots`")
  is framework code even in a headless setup; app components are presentational and do
  not know a stream exists.
- Slot values MUST validate against the block's slot schema at propose-time (§7.1).
  Frontends MUST refuse to render unregistered block types (defense in depth; such a
  proposal should have been `invalid`).
- **Slot content SHOULD come from app code, not model output.** The reference
  implementation sources slot values from an app-registered slot builder (§9.7): the
  model contributes intent and utterance params only, so even the rendered *text* of a
  proposal is app-authored. An implementation MAY let the model author slot values, but
  they MUST still pass the slot schema before render.

The framework MAY ship an optional batteries-included block pack (confirm, diff,
bulk-preview, form) as a **separate package** — never a core dependency.

## 9. Seam interfaces

What the app implements. Signatures are given in language-neutral pseudocode; the Rust
reference lib expresses them as traits, the TS lib as interfaces.

**Framework owns:** the envelope and protocol, the propose-only state machine and
dry-run hook, the registry abstraction, the validation pipeline (propose-time and
confirm-time), the agent loop, and the frontend block router.

**App plugs in:** everything below.

### 9.1 Action definitions

Registry entries per §4 — the app authors them; the framework only reads them.

### 9.2 Handlers

```
handler(params: ValidatedParams, principal: Principal) -> Result<HandlerResult, HandlerError>
dry_run(params: ValidatedParams, principal: Principal) -> Result<DryRunPreview, HandlerError>   // required iff mutates
```

Handlers are the app's normal execution path. The framework never constructs a
principal; it threads through the one the transport authenticated (§10). No SQL, RLS,
or storage assumption — `dry_run` is just a function that returns a permission-correct
preview.

### 9.3 Authorization resolver

```
authorize(principal: Principal, action_id: string, params: ValidatedParams) -> Allow | Deny(reason)
```

Called at propose time and again at confirm time, and before every read of a view (§4.4),
with the action's or the view's `id`. The framework treats it as opaque; the app maps it onto
its real permission system. A registry entry's `authz_key` is the app's own key for that
mapping: the framework never reads it, and an app that decides by key looks it up from the
`id`.

### 9.4 LLM provider

```
LlmProvider:
  complete(messages, tools) -> stream of (text deltas | tool calls)
```

The single seam through which model access flows. Self-hosting story lives entirely
here: BYO API key, fully local (e.g. Ollama, zero egress), or an internal gateway.
Weaker local models put more weight on registry `description` quality and on
validation/disambiguation — propose-only makes a bad selection safe, not silent; ship
action-mapping evals (utterance + context → expected action) against recommended local
models.

### 9.5 Context shape

The app defines what a context snapshot contains (§6.2 gives the reference shape) and
how context-sourced params are extracted from it. The framework only guarantees the
one-way flow: context comes from the app, and only the framework — never the model —
writes context-sourced params.

### 9.6 Block components

One frontend component per registered block type, receiving typed slots. Registered with
the block router; otherwise plain app code.

### 9.7 Slot builders

```
build_slots(params: ValidatedParams, preview: DryRunPreview?) -> Slots
```

Backend-side, per action, optional (absent → empty slots). Turns validated params and
the dry-run preview into the slot values for the action's block type. Runs inside
propose-time validation, before the slot schema check (§7.1 step 4), so its output is
schema-validated like any other slot source. Keeping slot content app-authored closes
the last generative surface in the rendered UI (§8): the model selects, the app phrases.

### 9.8 Agent mandate (optional)

```
mandate(principal: Principal, action_id: string, params: ValidatedParams,
        preview: DryRunPreview?) -> Allow | Deny(reason)
```

A second, optional permission layer distinct from §9.3: not "may this user do X" but
"did this user authorize the *agent* to bring them X". It expresses the delegation
contract between user and agent — e.g. "never bulk deletes", "nothing touching more
than 20 records", "read-only actions only".

- A mandate MUST only **narrow**: effective permission is
  `authorize(principal, …) ∧ mandate(principal → agent, …)`. It can never grant
  anything the app's authorization denies.
- It SHOULD be evaluated at propose time so an out-of-mandate proposal is `invalid`
  and never renders — this is the defense against confirmation fatigue: a
  prompt-injected model cannot even *ask* for an action outside the mandate.
- Because mandates naturally reference blast radius, the hook receives the dry-run
  preview; implementations evaluating `affected_count` rules run the mandate after
  the dry-run step of §7.1.
- Like every seam, the policy engine behind it is the app's choice. Analyzable policy
  languages (e.g. Cedar) suit user-editable, auditable mandates well; the closed
  action registry enumerates directly into such a policy schema. This spec mandates
  the hook's semantics, not an engine.

### 9.9 View readers

```
read_view(params: ValidatedParams, principal: Principal) -> Result<ViewData, HandlerError>
```

Backend-side, one per registered view (§4.4), REQUIRED for every view. `params` are the
view's context-sourced params, filled by the framework. `ViewData` is a JSON value the
app shapes for a reader that is a language model: a small projection with the field
names a person would use, not a table dump.

A reader MUST be side-effect-free and MUST compute its data under the principal's own
data-access rules, exactly as `dry_run` (§9.2): the model is shown what this user may
see, nothing more. The framework makes no assumption about how. The reader is the app's
own read path; the framework adds the checks of §4.4 around it and never reads app data
by any other means.

## 10. Deployment topology and auth chain

### 10.1 In-backend (reference topology)

Reference topology: the agent runs **in-backend** — a crate/module inside the app
backend process, not a separate service. Lowest latency, shares the request's
authorization context natively, no cross-service auth surface.

Auth chain:

```
user ↔ frontend            app's normal auth (OAuth 2.1 in the reference stack)
frontend ↔ agent           the envelope stream, authenticated AS THE USER
agent ↔ LLM                LlmProvider; the provider key is the agent's only credential
agent → backend            proposals only; execution happens on confirm,
                           via app handlers, under the user's credentials
```

The agent has no standing write access to anything. The agent feature MUST be cleanly
optional (feature flag, no degraded UI when off).

### 10.2 Standalone service topology

The agent MAY run as a **separate process** — a service the app deploys next to its
backend (the reference binary is `cleverhans serve`). Everything the framework owns
stays inside the service: the envelope and state machine, the validation pipeline, the
agent loop, context-param filling, and slot building. Everything the app owns — handlers
(§9.2), dry-run (§9.2), authorization (§9.3), view readers (§9.9), and transport
authentication — is reached over HTTP webhooks defined by the host webhook contract
(§14).

Auth chain:

```
user ↔ frontend            app's normal auth (unchanged)
frontend ↔ service         the envelope stream; the upgrade's credentials are
                           verified against the host's verify_session endpoint (§14.3) —
                           the framework still never constructs a principal
service ↔ LLM              LlmProvider; provider key held by the service
service → host             webhook calls (§14), authenticated service-to-service;
                           they carry the principal AS DATA, never user credentials
host → anything            execution under the host's own handler and authorization
                           path, exactly as §10.1
```

The service topology moves the §9 seam boundary onto the network; it does **not** move
the trust boundary of the propose-only model. The host remains the sole execution
authority: the service can only deliver validated, confirmed proposals to endpoints the
host implements, authenticates, and executes under its own rules.

## 11. Transport bindings

The envelope (§6) is the artifact; transport is a binding detail. A binding MUST provide:
an authenticated bidirectional stream per session, ordered delivery per direction, and a
faithful encoding of every envelope message.

**Reference binding: gRPC bidirectional stream.** The proto defines the envelope only —
`action_id` as a plain string, `params`/`slots` as generic structures
(`google.protobuf.Struct`, or per-action messages if stringly-typed maps bite). The
proto never enumerates actions; the registry evolves without proto changes.

**Lifecycle state is a string on the wire, not a proto enum.** `ProposalStateChanged.state`
carries the §7 state name (`"executed"`, `"expired"`, …) as a plain string, deliberately:

- The state set is already normative in §7 — a wire enum would duplicate the source of
  truth without adding safety the validation pipeline doesn't provide.
- Proto3 decodes an unrecognized enum value to `0`/`UNSPECIFIED`, so adding a state
  would make old clients silently *misread* new states. An unknown string degrades
  readably instead, keeping envelope evolution additive (§13).
- Strings keep every binding (JSON-RPC, tRPC, …) identical on this field instead of
  each inventing its own enum mapping.

Frontends MUST treat an unrecognized state as terminal and act on it no further —
fail closed, render nothing new.

Other conforming bindings (WebSocket + JSON-RPC, tRPC, SSE + POST upstream) are
explicitly welcome. The WebSocket + JSON binding of the reference implementation is
described formally by the AsyncAPI document [`spec/asyncapi.yaml`](asyncapi.yaml). It
selects the WebSocket subprotocol `cleverhans.v0.1` when the client offers it, and it
closes a session that ended (§6.3) with WebSocket close code `1008` (policy violation)
and the error's `code` as the close reason.

**The HTTP + NDJSON binding.** Each client message is one HTTP request, and the server
messages it produces are streamed back in the answer. It serves a frontend that reaches
the agent only through a server-side proxy that forwards plain HTTP requests and cannot
carry a WebSocket upgrade, and an app that authenticates every request. The requests of
one session take the place of the stream. The messages are the JSON encoding of §6,
unchanged. The routes live under a base path the app chooses, written `{base}` (for
example `/api/assistant`). Every request body is one JSON message with
`Content-Type: application/json`.

- **Opening a session.** `POST {base}/sessions`, the body an `Init`. When the agent
  accepts it, the binding answers `201` with `Content-Type: application/json` and the
  body `{"session_id": "<id>"}`. When the agent answers the `Init` with an `Error` (for
  example `unsupported_spec_version`), the binding answers `400` with that `Error` as the
  body and keeps no session. A body that is a message of another type, also of a type
  the binding does not know, is answered `400` with an `Error` whose `code` is
  `init_required`: there is no session yet in which to ignore it. A body that is not a
  message (not JSON, or a missing or mistyped field) is answered `400` with an `Error`
  whose `code` is `malformed_event`, and opens nothing. The error codes are those of the
  WebSocket binding. The reference agent answers an accepted `Init` with no message.
- **Session ID.** The binding generates it from at least 128 random bits of a
  cryptographically secure source, writes it with URL-safe characters only, and MUST NOT
  derive it from the principal. It is not a credential: every request authenticates.
- **Sending a message.** `POST {base}/sessions/{session_id}/events`, the body exactly
  one client message. The binding answers `200` with
  `Content-Type: application/x-ndjson`: every server message the agent emits for that
  client message, in order, one JSON object per line, each line ended by `\n`, written
  as it is produced. The answer ends when the agent has finished handling the message. A
  message of a type the binding does not know is ignored (§13): `200` with an empty body.
  A malformed message is answered with an `Error` whose `code` is `malformed_event` and
  whose `recoverable` is `true`, and the session continues. An `Init` on an open session
  is handled as on the WebSocket binding.
- **Authentication on every request.** The binding MUST authenticate every request on
  both routes and MUST NOT rely on the credentials of an earlier request. A session
  belongs to the principal that opened it. The app tells the binding how to recognize
  the same principal across requests: a stable identity such as a user ID, not a token,
  which changes when it is refreshed. A request of another principal is answered as if
  the session did not exist. Otherwise the binding gives the agent the principal of this
  request before the message is handled, so a refreshed credential or a changed
  permission applies to that message. The session stays bound to one principal (§6.1);
  only the value is fresh. A request refused before its message is read (authentication,
  media type, body size) gets an HTTP status and no envelope message.
- **A session that does not exist for the caller.** A session ID that is unknown, has
  expired, has ended or belongs to another principal is answered `404`, with nothing
  that tells these cases apart. A client treats `404` as the end of the session.
- **Order.** The binding handles the messages of one session one at a time, in the order
  their requests reach it. A request that arrives while the session handles an earlier
  message waits for it; it is not refused. Requests in flight at the same time have no
  order the client can rely on, so a client SHOULD send the next message of a session
  only after the answer to the previous one has ended. The reference React transport
  (`createHttpTransport`) does.
- **The end of a session.** After the agent sends an `Error` with `recoverable: false`
  (§6.3), the binding removes the session: the answer that carries the error ends, and
  every later request for the session is answered `404`.
- **Lifetime.** A binding MAY remove a session that has not been used for some time, and
  MAY limit the sessions of one principal and in total; a request for a removed session
  is answered `404`. The reference binding keeps sessions in memory, removes a session
  after 30 minutes without a request, removes a principal's least recently used session
  when that principal opens one more than five, and answers `503` to a new session when
  it holds its total limit.
- **No subprotocol and no close codes.** `404` and the `Error` messages carry what the
  WebSocket binding's subprotocol and close frame carry.

The agent sends messages only in answer to a client message, so the answers are the
only channel from the agent to the client that this binding needs.

Language-neutral conformance vectors for the behavior this
spec mandates live in [`spec/vectors/`](vectors/README.md); a conforming
implementation is expected to pass them. MCP is intentionally **not** the in-app transport — it earns its
place only for *external* agents driving the same action registry; for a first-party
in-app agent it is overhead.

## 12. Security invariants (normative summary)

1. The agent MUST NOT hold write credentials to the app. Its only credential is the LLM
   provider key.
2. The agent MUST only reference registered action IDs and block types; anything else is
   `invalid` and unrendered.
3. A proposal MUST NOT execute anything. Execution requires explicit user confirmation.
4. Execution MUST run through the app's own handler and authorization path, as the
   authenticated principal.
5. Context-sourced params MUST be filled by the framework from app context, never by
   the model.
6. The model MUST NOT emit concrete record-ID lists; bulk intent is expressed as
   predicates the app resolves under the user's data-access rules.
7. Dry-run previews MUST be side-effect-free and computed under the principal's own
   permissions.
8. Confirm-time revalidation MUST run the full validation pipeline; a stale or
   tampered confirm MUST NOT execute.
9. Authorization MUST be checked at propose time and again at confirm time.
10. The rendered UI vocabulary MUST be closed: registered block types, typed slots,
    schema-validated before render.

Invariants 11–14 apply to the standalone service topology (§10.2):

11. **Webhook endpoints are execution surface.** A host MUST authenticate every webhook
    call as coming from its agent service (bearer secret at minimum; mTLS where
    available) and MUST NOT expose these endpoints to end users or the public internet
    unauthenticated.
12. **No standing user credentials in the service.** The service forwards the client's
    transport credentials to `verify_session` exactly once, at session establishment,
    and MUST NOT retain or re-forward them. After establishment, webhook calls carry
    the principal *as data*, never a credential. (Extends invariant 1: the service's
    only credentials are the LLM provider key and the host service secret.)
13. **The principal is opaque and echoed verbatim.** The service MUST send the
    `principal` value returned by `verify_session` byte-identical on every webhook call
    for that session and MUST NOT construct, merge, or mutate it. A host that places
    the service outside its trust boundary SHOULD make the principal a verifiable token
    (signed claims or an opaque session reference) and re-verify it per call — the wire
    shape is identical either way; that is the point of opacity.
14. **Execute is idempotent.** Hosts MUST implement the execute endpoint idempotently,
    keyed on the request's `idempotency_key` (§14.6). This is what makes bounded retry
    after delivery failure safe.

Invariants 15–18 apply to a registry that declares views or suggestion points (§4.4,
§4.5):

15. **Reads are a closed vocabulary.** The model MUST be shown app data only through
    registered views, read by the framework. The model MUST NOT be able to request,
    name or parameterize a read.
16. **A read is the user's read.** View data MUST be computed side-effect-free under the
    principal's own data-access rules, and authorization and the mandate MUST be checked
    at every read. A read that is denied, fails or exceeds the size bound shows the
    model nothing.
17. **What was read grants nothing.** View data MUST be presented to the model as data,
    not as instructions, and MUST NOT fill a context-sourced param or bypass any step of
    §7.1. A proposal built in a turn that read views is validated, confirmed and
    executed exactly as any other.
18. **A suggested value is not applied.** The agent MUST NOT act on a suggested value. It
    is validated against the declared type, delivered to the frontend and shown to the
    user; applying it is the user's act, through the app's own path.

## 13. Versioning

- **Spec:** semver on this document; `Init.spec_version` lets endpoints negotiate or
  reject.
- **Envelope:** additive evolution only within a major version — new optional fields
  and new message types; existing field semantics never change. A receiver, agent or
  client, MUST ignore a message whose type it does not know (in the JSON encoding, an
  object whose `type` is a string the receiver does not know), without answering it. A
  message of a known type with a missing or mistyped field is malformed, not unknown.
- **Registry:** evolves freely and independently of the envelope; adding an action is
  an app-side edit plus codegen, with no protocol change. This decoupling is the point.
- **Schemas:** the JSON Schemas in `spec/schemas/` follow this document's version (their
  `$id` names the wire version, `v0.1`). The envelope schemas leave every message open to
  unknown fields, so additive evolution validates.
- **Webhook contract (§14):** versioned independently of this document, as an integer
  carried in `X-CleverHans-Webhook-Version`. Like the gRPC and WS bindings, the webhook
  contract is a binding-layer artifact: it evolves additively (new optional fields, new
  optional endpoints) without touching envelope or registry versioning.

The reference repository enforces the additive rule for the JSON Schemas in
`spec/schemas/` and `spec/webhook/schemas/`: a test compares each with its snapshot from
the last release in `spec/baseline/` and fails on any change that is not an addition,
unless `spec/baseline/breaks.json` records the break with a reason.

## 14. Host webhook contract (service topology)

The normative wire contract between an agent service (§10.2) and the host application.
A host in any language becomes serve-compatible by implementing these endpoints;
conformance vectors live in `spec/vectors/webhook/` and machine-readable body schemas
(non-normative implementer aids) in `spec/webhook/schemas/`.

### 14.1 Model

HTTP POST endpoints, host-implemented, service-called. The host never calls the
service. All bodies are JSON (`application/json`). Endpoint paths are deployment
configuration.

| Endpoint | Required | Seam |
|---|---|---|
| `verify_session` | yes | transport authentication (§10.2) |
| `authorize` | yes | §9.3 — a host with no per-action permissions returns `{"decision":"allow"}` unconditionally; a trivial handler is cheaper than an optional endpoint in the contract |
| `dry_run` | iff any registered action has `mutates: true` | §9.2 dry-run |
| `execute` | yes | §9.2 handler |
| `build_slots` | optional, per action (§14.9) | §9.7 slot builder |
| `read_view` | iff the registry declares views (§14.10) | §9.9 view reader |

Context-param resolution does **not** cross the wire: context params are filled by the
service from the registry's `context_params` mapping (§4.1). Slots come from declarative
slot configuration in the service (§9.7 semantics, app-authored) — or, per action, from
the optional `build_slots` endpoint (§14.9) when a deployment wants host-computed slot
content.

The agent mandate (§9.8) does not cross the wire either: it is an optional seam, and
contract version 1 has no endpoint for it. A host that needs a mandate applies it in its
`authorize` endpoint, which is asked before every proposal and every view read.

### 14.2 Headers

| Header | Semantics |
|---|---|
| `Authorization: Bearer <service-secret>` | Service-to-service credential from deployment config. The host MUST verify it on all endpoints (invariant 11). |
| `X-CleverHans-Webhook-Version: 1` | Contract version. The host MUST reject an unknown version with `400` and body `{"error": "unsupported_webhook_version", "supported": [1]}`; the service MUST treat that as fatal misconfiguration — fail closed, log, do not degrade. |
| `X-CleverHans-Delivery: <uuid>` | Unique per HTTP attempt (changes on retry). Log correlation only; NOT the idempotency key. |
| `X-CleverHans-Signature: t=<unix>,v1=<hex>` | OPTIONAL payload signature; see below. |
| `Content-Type: application/json` | Both directions. |

The user's credentials appear only in the `verify_session` body, never in the headers of
the other calls, and never after session establishment (invariant 12).

**Payload signing (optional).** A service configured with a signing key MUST add
`X-CleverHans-Signature: t=<unix>,v1=<hex>` to every delivery, where `<unix>` is the
current time in seconds and `<hex>` is lowercase
`HMAC-SHA256(key, "<t>" || "." || body)` computed over the **exact body bytes as sent**
— implementations MUST sign the serialized bytes they transmit, never a
re-serialization. A verifying host MUST reject (401) a delivery whose timestamp is
outside its skew window (RECOMMENDED default: 5 minutes), whose signature matches no
configured key, or — when the host requires signatures — that carries no signature at
all; comparison MUST be constant-time. During key rotation a host MAY accept several
keys, and a header MAY carry several `v1=` pairs; any valid pair passes. The header is
additive: hosts that ignore it lose nothing, and the webhook version stays 1. What it
buys a verifying host: the credential never travels the wire (a logged request leaks no
minting capability, unlike the bearer secret), payload integrity across
TLS-terminating middleboxes, and a bounded replay window. Known-answer vector for
implementers: key `test-signing-key`, t `1700000000`, body
`{"kind":"execute","params":{}}` →
`t=1700000000,v1=54043b28f3ce9c05dd923645ca289ac7cee7910b87042a03b29677cef8ffdf50`.

### 14.3 `verify_session`

Called once per envelope-stream establishment (e.g. WebSocket upgrade), before any
envelope traffic.

Request:

```
{ "webhook_version": 1,
  "session_id": "s_9f2…",
  "headers": { "authorization": "Bearer eyJ…", "cookie": "sid=…" } }
```

`headers` contains only the configured forward-allowlist (default: `authorization`,
`cookie`), keys lowercased.

| Host response | Service behavior |
|---|---|
| `200 {"principal": <any JSON>}` | Stream established. `principal` is stored verbatim for the session and echoed on every subsequent call (invariant 13). Whether it is plain claims or a signed/reference token the host re-verifies per call is the host's choice. |
| `401` / `403` (optional body `{"reason": "…"}`) | Stream refused with the same status. |
| Any other status, malformed body, timeout, network error | Stream refused with `503`. Fail closed. |

### 14.4 `authorize`

Request:

```
{ "webhook_version": 1,
  "kind": "authorize",
  "session_id": "s_9f2…",
  "action_id": "transaction.coBuyer.remove",
  "params": { "transactionId": "tx_581" },
  "principal": <verbatim echo> }
```

Before a view is read (§4.4), the same request is sent with the view's ID in
`action_id` and the view's context-filled params in `params`. A host that registers
views MUST decide these requests as it decides those for actions; a deny means the view
is not shown.

`params` are the fully validated, context-filled params — exactly what §9.3 receives
in-process. Called at propose time and again at confirm time (§12.9); the request does
not distinguish the phases in v1 (a `phase` field is reserved additive).

Response: `200 {"decision": "allow"}` or `200 {"decision": "deny", "reason": "…"}`.
Deny is a *successful* delivery, hence `200` — HTTP status is reserved for
transport/auth/protocol failure.

| Failure | At propose time | At confirm time |
|---|---|---|
| Non-200, timeout, network error, malformed body | Treated as deny: candidate `invalid`, unrendered | Proposal `expired` |

Fail closed, always.

### 14.5 `dry_run`

Request: same common shape with `"kind": "dry_run"`. Called during propose-time
validation and again during confirm-time revalidation (§7.3 step 1).

Response: `200 {"outcome": "preview", "preview": <DryRunPreview §6.4>}` (an empty
object is a valid preview; all fields default) or
`200 {"outcome": "rejected", "reason": "…"}`.

| Host behavior | At propose time | At confirm time |
|---|---|---|
| `{"outcome": "rejected"}` | Proposal `invalid` (unrendered; reason available to the model) | `expired` |
| 5xx / timeout / network error / malformed body | `invalid` | `expired` |
| 401/403/404/400-version (service misconfiguration) | `invalid`; service logs at error level | `expired` |

Cross-reference §12.7: no permission-correct preview → no rendered mutating proposal,
and never execution.

### 14.6 `execute`

Fires only from the confirm path, after confirm-time revalidation.

Request: common shape with `"kind": "execute"`, plus:

- `"idempotency_key"`: a UUID minted once per confirmed execution, **stable across
  retry attempts** of that execution.
- `"attempt"`: integer, 1-based, increments per retry.

| Host response | Proposal state | `ProposalStateChanged` |
|---|---|---|
| `200 {"outcome": "executed", "result": <json>}` | `executed` | `result` carries the JSON |
| `200 {"outcome": "rejected", "reason": "…"}` | `failed` | `reason` = host reason |
| 5xx / malformed 200 body | `failed` — an answered call is never retried | generic reason |
| Timeout / connection error | service MAY retry up to a bounded attempt count with backoff — safe only because of invariant 14 — then `failed` with reason `"execution outcome unknown"` | see caveat |
| 401/403/404/400-version | `failed`; fatal-misconfiguration log | generic reason |

**A `failed` state resulting from delivery failure does NOT assert non-execution; it
asserts the outcome is unknown to the agent.** The host owns the source of truth for
whether the mutation happened; the idempotency requirement (invariant 14) is what lets
a retry resolve the ambiguity rather than double-execute. Re-delivery of the same
`idempotency_key` MUST return the outcome of the first execution (or perform it if it
never happened), never execute twice.

### 14.7 Timeouts

Defaults, deployment-configurable: `verify_session` 5 s, `authorize` 5 s, `dry_run`
10 s, `execute` 30 s, `build_slots` 10 s, `read_view` 10 s. Every timeout maps per the
tables above; nothing times out into an open-failed state, and only `execute` is ever
retried.

### 14.8 Transport security

Service-to-host traffic runs over loopback or TLS. The reference implementation refuses
to start with a non-loopback plaintext upstream URL or without a service secret, absent
explicit `danger_`-prefixed configuration overrides. mTLS is recommended where the
deployment supports it (deployment note, not contract).

### 14.9 `build_slots` (optional)

Host-authored dynamic slot content — the wire form of the §9.7 slot builder, for
deployments where declarative slot configuration cannot phrase a card (e.g. text
composed from utterance params). Configured per action; actions without it use the
service's declarative slot configuration. When both are configured for one action, the
endpoint wins.

Called wherever the §9.7 builder runs: inside propose-time validation after the dry-run
step (the request carries the preview) and before the slot schema check, and again
during confirm-time revalidation (§7.3 step 1).

Request: the common seam shape with `"kind": "build_slots"`, plus:

```
{ …,
  "preview": <DryRunPreview §6.4> | null }
```

`preview` is `null` for non-mutating actions.

Response: `200 {"slots": { "<slot>": <value>, … }}`. No outcome envelope — slot
building is presentation, not a gate; `authorize` (§14.4) and `dry_run` (§14.5) are the
gates. The returned slots MUST pass the block type's slot schema (§7.1 step 4) exactly
like any other slot source — the closed rendered-UI vocabulary (§12.10) is unchanged.

| Host behavior | At propose time | At confirm time |
|---|---|---|
| Non-200, timeout, network error, malformed body | Proposal `invalid` (unrendered) | `expired` |
| `200` slots failing the block schema | `invalid` (schema check, §7.1) | `expired` |

Fail closed, always; never retried. A wrong card is a trust bug even when execution is
safe — silence beats guessing, exactly as §5's decline-over-guess rule.

### 14.10 `read_view` (views)

The wire form of the §9.9 view reader. A host implements it when its registry declares
views (§4.4); a service MUST refuse to start with a registry that declares a view for
which no `read_view` endpoint is configured.

Called once for each view a turn reads (§4.4), after the `authorize` call for that view
(§14.4) allowed it.

Request:

```
{ "webhook_version": 1,
  "kind": "read_view",
  "session_id": "s_9f2…",
  "view_id": "entry.detail",
  "params": { "entryId": "te_77" },
  "principal": <verbatim echo> }
```

`params` are the view's context-filled params. The request names the view in `view_id`;
it carries no `action_id`.

Response: `200 {"outcome": "data", "data": <any JSON>}` or
`200 {"outcome": "rejected", "reason": "…"}`. As for `dry_run` (§14.5), a refusal is a
successful delivery. The host MUST compute `data` side-effect-free and under the
principal's own data-access rules (§9.9, §12.16).

| Host behavior | Effect on the turn |
|---|---|
| `{"outcome": "data"}` | The data is shown to the model, if it is within the service's size bound (§4.4) |
| `{"outcome": "rejected"}` | The view is not shown; the turn goes on without it |
| Non-200, timeout, network error, malformed body | The view is not shown; the turn goes on without it |
| 400/401/403/404 (service misconfiguration) | The view is not shown; service logs at error level |

Fail closed, always; never retried. The `reason` of a refusal is for the service's logs:
it is not shown to the model. A host SHOULD answer `404` for a view ID it does not know.

## Appendix A — worked example

User is on `/transactions/tx_581` (context: `route`, `selected_record_id = "tx_581"`)
and types *"remove the co-buyer from this transaction"*.

1. `ContextUpdate` already gave the agent the snapshot (`context_seq = 7`).
2. Model selects `transaction.coBuyer.remove` from the tool list and emits utterance
   params: `{}` (nothing needed from the utterance beyond intent).
3. Framework fills context param `transactionId = "tx_581"` — model never saw or set it.
4. Validation: action exists ✓, params typecheck ✓, `authorize(user,
   "transaction.coBuyer.remove", …)` ✓, action `mutates` → dry-run runs under the
   user's permissions → `{ affected_count: 1, sample_ids: ["cb_112"], summary:
   "Remove co-buyer Jane Doe from TX-581" }`.
5. `ActionProposal` emitted: `block_type = "confirm"`, slots
   `{ title: "Remove co-buyer", detail: "Jane Doe · TX-581" }`, preview attached,
   `context_seq = 7`.
6. Frontend block router mounts the app's `confirm` component. User clicks confirm →
   `ConfirmAction { proposal_id }`.
7. Framework revalidates against current state, then invokes the registered handler as
   the user. `ProposalStateChanged { state: "executed", result: … }` flows back; the
   model gets the outcome as context for its next turn.

At no point did the agent hold a credential, touch a record ID it invented, produce
markup, or execute anything.

## Appendix B — worked example: a suggested comment

The app registers a view `entry.detail` (the open time entry: project, date, hours) and a
view `entry.recentComments` (the user's last ten comments on the same project). It
registers a suggestion point `entry.comment.suggest` with those two views, the
description *"Suggest a short comment for this time entry, in the style of the user's
earlier comments"* and `value: string`. The comment field has a "suggest" button.

1. The user opens an entry without a comment and presses the button. The frontend sends
   `RequestSuggestion { suggestion_id: "entry.comment.suggest", request_id: "rq_1" }`.
2. The framework fills `entryId` for both views from the context snapshot, asks the
   authz seam and the mandate for each view, and calls each reader as the user. The
   readers return what this user may see.
3. The model is shown the point's description and the two views as data. It is offered
   one thing: to return a string. It returns *"Sprint review and planning"*.
4. The framework checks that the value is a string and emits
   `SuggestionResult { request_id: "rq_1", suggestion_id: "entry.comment.suggest",
   status: "suggested", value: "Sprint review and planning", proposal_ids: [] }`.
5. The frontend puts the text in the field as a draft. The user changes a word and
   saves the entry through the app's normal save.

The agent read two projections the app chose, as the user. It wrote nothing: the comment
reached the database through the same form and the same permission check as a comment
the user typed.
