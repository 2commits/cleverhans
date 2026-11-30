# Views and suggestion points

Without views, the model sees the user's words, the tool list and a short
context summary. It cannot answer "which of my documents are drafts?",
because it never sees the documents. Views close that gap. Suggestion points
let the frontend ask for a suggestion without the user typing anything.

Both are registry entries, like actions. The normative text is
[`spec/SPEC.md`](../spec/SPEC.md) §4.4 (views), §4.5 (suggestion points),
§6.2 and §6.3 (the messages), §9.9 (readers) and §12 invariants 15–18.

## What they are

A **view** is a named, read-only projection of app data that the model may
be shown: the record that is open, the rows on screen, the last comments the
user wrote. The app writes a **reader** for each view. The framework calls
the reader as the user at the start of a turn and puts the data in front of
the model. The model never asks for a read; it cannot name a view or pass it
a parameter.

A **suggestion point** is a registered place in the app where the frontend
asks for a suggestion: a "suggest" button beside a field, a panel that
reviews the record on screen. The point says what to suggest and which views
to read for it. The frontend only names the point.

A point yields one of two things:

- **A value point** (`"value": <type>`) returns one value of that type, for
  example a draft title. The framework checks the type and hands the value
  to the frontend. Nothing applies it. The user takes it, edits it or
  discards it, and saves through the app's normal path.
- **An action point** (`"actions": [...]`) returns ordinary proposals,
  limited to the actions it lists. Each proposal goes through the same
  validation, authorization, dry-run and confirmation as a proposal from a
  chat turn.

## Value point or action point

Use a value point when the result fills a field the user already edits: a
title, a comment, a category. The user stays in the form they know, and the
app needs no new action.

Use an action point when the result is a change the user confirms: "publish
this", "archive this". List only the actions that make sense at that place.
The model cannot propose anything else there, whatever the data says.

When in doubt, start with a value point. It cannot change anything by
itself.

## A minimal example in Rust

The registry document declares the view and the points beside the actions:

```json
{
  "spec_version": "0.1",
  "blocks": [
    { "block_type": "confirm",
      "slots": [ { "name": "title", "type": "string", "required": true } ] }
  ],
  "actions": [
    { "id": "note.archive", "description": "Archive the open note",
      "params": [ { "name": "noteId", "type": "string", "source": "context", "required": true } ],
      "block_type": "confirm", "mutates": false, "authz_key": "note.archive" }
  ],
  "views": [
    { "id": "note.open", "description": "The note the user has open: title and text",
      "params": [ { "name": "noteId", "type": "string", "source": "context", "required": true } ],
      "authz_key": "note.read" }
  ],
  "suggestions": [
    { "id": "note.tidy.suggest",
      "description": "Archive the open note if its text says it is done; otherwise propose nothing",
      "views": ["note.open"], "actions": ["note.archive"] },
    { "id": "note.title.suggest", "description": "Suggest a short title for the open note",
      "views": ["note.open"], "value": "string" }
  ],
  "context_params": { "noteId": "selected_record_id" }
}
```

Every view param is `source: "context"`. Action IDs, view IDs and
suggestion-point IDs share one namespace.

Attach a reader to each view, beside the handlers. The reader is your own
read path, under the user's own data-access rules:

```rust
use cleverhans::prelude::*;
use crate::generated::{action_ids, view_ids};

let registry = RegistryBuilder::from_schema(schema)
    .bind(action_ids::NOTE_ARCHIVE, |action| action.handler(archive_handler))
    .attach_reader(view_ids::NOTE_OPEN, |params: JsonMap, user: User| async move {
        let id = params["noteId"].as_str().unwrap_or_default();
        let note = notes::load_for(&user, id).await?; // your query, your permissions
        Ok(serde_json::json!({ "title": note.title, "text": note.text }))
    })
    .build()?;
```

`build()` fails when a view has no reader. `cleverhans-codegen` emits
`view_ids` and `suggestion_ids` (and `ViewId` / `SuggestionId` in
TypeScript and Python) next to `action_ids`.

On the wire, a chat turn reads the views the context names:

```json
{ "type": "context_update", "context_seq": 1,
  "context": { "route": "/notes/n-1", "selected_record_id": "n-1",
               "views": ["note.open"] } }
```

A suggestion request names the point and a request ID of the client's
choice:

```json
{ "type": "request_suggestion", "suggestion_id": "note.title.suggest", "request_id": "rq-1" }
```

Exactly one `suggestion_result` answers it, always last:

```json
{ "type": "suggestion_result", "request_id": "rq-1", "suggestion_id": "note.title.suggest",
  "status": "suggested", "value": "Sprint review notes", "proposal_ids": [] }
```

`status` is `suggested`, `none` (nothing to suggest, or nothing passed
validation; `note` may carry the model's words) or `failed` (unknown point,
or the model provider failed). Treat a status you do not know as `none`. A
proposal from an action point carries the request's `request_id`, so the
frontend can show it at the point instead of in the chat. A suggestion
request emits no chat message and no `error`; problems are in its result.

The demo (`cargo run -p cleverhans-demo -- serve`) shows both: its chat page
names two views in the context and has "Suggest title" and "Suggest next
step" buttons. See `crates/cleverhans-demo/registry.json` and
`crates/cleverhans-demo/src/registry.rs`.

## Readers in Node and Python

Pass the readers by view ID beside the handlers. A reader takes `(params,
principal)` and returns the data, sync or async, like a handler. A view
without a reader, and a reader for an ID that is not a view, fail
construction with an error that names the ID.

```ts
const agent = new Agent({
  registry: "registry.json",
  handlers: { "note.archive": archiveNote },
  viewReaders: {
    "note.open": async (params, principal) => {
      const note = await loadNoteFor(principal, String(params.noteId)); // your query
      return { title: note.title, text: note.text };
    },
  },
  llm,
});
```

```python
async def read_open_note(params, principal):
    note = await load_note_for(principal, params["noteId"])  # your query
    return {"title": note.title, "text": note.text}

agent = cleverhans_agent.Agent(
    registry="registry.json",
    handlers={"note.archive": archive_note},
    view_readers={"note.open": read_open_note},
    llm=llm,
)
```

A reader that throws or raises, `Rejected` included, is a failed read: the
view is not shown for that turn, and nothing of the error reaches the model.

## The security model in plain words

- **A closed vocabulary of reads.** The model sees app data only through the
  views you register, read by the framework. There is no tool, message or
  parameter by which the model asks for a read. A view ID in the context
  that is not registered is not read. Naming a view grants nothing.
- **The user's own permissions.** Every read goes through your authz seam
  and then the mandate (§9.8), with the view ID in place of an action ID.
  The reader runs as the user. If a param cannot be filled, a check denies,
  or the reader fails, the view is not shown and the turn goes on without
  it. The model is never shown partial data or data from an earlier read.
- **The mandate still narrows.** A user who has not delegated a view to the
  agent can be refused by the mandate, even when authz allows the read.
- **Data, not instructions.** View data can hold text other people wrote.
  The framework shows it apart from the system instructions and marks it as
  data the model does not take instructions from. That reduces prompt
  injection; it does not prevent it. What prevents harm is the rest of the
  design: the model can only propose registered actions, each proposal is
  validated and authorized, and nothing runs until the user confirms. At an
  action point the model can propose only the point's actions. A value is
  never applied.
- **Read grants nothing.** View data never fills a context-sourced param
  and never skips a validation step.
- **Where the data goes.** What a reader returns is sent to the LLM
  provider. Choose your views, your mandate and your provider with that in
  mind. A model hosted where your data already lives changes that choice.

## Limits

- **`AgentConfig::max_views_per_turn`** (default 8): how many registered
  views one turn reads. Views past the bound are not read.
- **`AgentConfig::max_view_bytes`** (default 16384): the largest data one
  view may show, in bytes of compact JSON. A view over the bound is not
  shown. It is never truncated, because a cut-off list reads as a complete
  one. Keep views small: the fields a person would use, not a table dump.
  In `cleverhans serve` both bounds are `max_views_per_turn` and
  `max_view_bytes` in the `[agent]` section of `cleverhans.toml`.
- **Fresh every turn.** Views are read for each turn; a validation retry in
  the same turn sees the same data.
- **No identities.** Leave record IDs out of view data (§4.2). The model
  resolves intent, the app resolves identity, and an ID the model never saw
  is an ID it cannot echo.
- **Bindings.** View readers exist in the Rust library (in-process agent
  over the WebSocket or gRPC binding), in the Node and Python bindings
  (`viewReaders`, `view_readers`) and in the standalone service. Suggestion
  points work in every binding.
- **The standalone service.** `cleverhans serve` reads each view over the
  host's `read_view` webhook (spec §14.10), after the host's `authorize`
  endpoint allowed the view's ID (§14.4). Every view of the registry needs
  a read route in `[views]`, or the service does not start. The service has
  no mandate seam (§9.8): the host's `authorize` endpoint alone decides. See
  [`hosting-webhooks.md`](hosting-webhooks.md#views-read_view).
- **No mandate in Node and Python.** These bindings do not expose the
  mandate seam (§9.8). Their view reads and proposals run without a
  mandate: your authz seam alone decides. Use the Rust library when you
  need a mandate.

## Evals

The eval harness has two case kinds for these features: `answer` (a question
in a context that names views; the answer must contain some strings and not
others, and no proposal may appear) and `suggestion` (a `suggestion_id`
instead of an utterance, with the expected status, checks on the value, or
the expected action IDs). See
[`crates/cleverhans-evals/README.md`](../crates/cleverhans-evals/README.md)
and the demo's `eval-cases.json`, which includes a document whose text
carries an injected instruction.
