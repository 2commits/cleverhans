# Proposal: points that take the user's words

- Status: proposal. Nothing here is decided or built.
- Target: spec 0.1.9 and later drafts (the wire version stays `0.1`), packages 0.4.0. One later change (section 8) is for a release after that.
- Reads with: [SPEC.md](../../spec/SPEC.md) sections 4.2, 4.4, 4.5, 5, 6.2, 6.3, 6.4, 7.3, 7.4, 9.4, 12 and 13.

## Why

An app that uses CleverHans for working hours ran its chat in a pilot for two weeks. No change was confirmed through the chat. The same app's suggestion points (a draft note behind a button) work without complaint.

The difference is in the protocol, not in the app:

- A chat turn has an open question and a closed answer. A user asks for anything, and each miss reads as a failure of the assistant.
- A suggestion point has both ends closed. The app fixes what is asked, what is read and what shape the answer has. A point that has nothing to give shows at most one line.

A point cannot take one line from the user today. So an app that wants "one line in, one proposal out" must use the chat, with its history, its prose and its second completion after a failed call.

A measurement shows what the closed form gives. One line of the user (in Danish, for example "2t acme i dag"), a list of project names and a calendar went to a small local model. The model answered with a tool call, and the app found the record.

| Setup | Result |
|---|---|
| The model's reasoning on, the server's default | Median 11.5 seconds a call; 4 of 87 calls passed 50 seconds |
| Reasoning off | Median 2.4 seconds; the longest call 3.1 seconds |
| No way to refuse but prose | Six lines asked for something the tools cannot do. The model made a proposal in 12 of their 18 answers |
| A tool to refuse with | It refused in 17 or 18 of the 18 answers, in four setups |
| A value of type `json` (the model sees the schema `{}`) | The shape was wrong in each run that gave a value |
| The same value with a schema | The shape was right in 7 of 8 runs; one run gave no value |
| 20 lines held back until the setup was fixed, three runs a line, reasoning off, refusal tool | 38 of 39 answers right on the lines that ask for a change |

Each row is one of the changes below.

## 1. A suggestion request carries the user's text

**Today.** `RequestSuggestion` has `suggestion_id` and `request_id` (section 6.2). The point's `description` takes the place of the utterance (section 5).

**Change.** `RequestSuggestion` gets an optional `input`, a string. A suggestion point gets an optional `input` entry in the registry:

```json
{
  "id": "time.entry.quick",
  "description": "Turn the user's line into one change of their own hours.",
  "input": { "max_chars": 200 },
  "views": ["time.projects"],
  "actions": ["time.entry.set"]
}
```

Rules:

- The agent shows the model the point's description, then the input, marked as the user's words. The input is an utterance, not view data: utterance-sourced params come from it. A point that yields a value reads the input in the same way.
- `max_chars` is required in the entry. It counts Unicode scalar values.
- A point with `input` in the registry needs it: a request without `input`, or with one that is empty after trimming, closes with `failed`.
- A point without `input` in the registry takes none. A request that carries `input` for such a point, or an input over `max_chars`, closes with `failed`. Fail closed.
- The chat history is not shown, as for every suggestion request. The input is not added to the history. What a point adds to the history today (the note of a proposal) stays as it is.

**Touches.** `crates/cleverhans-core/src/envelope.rs` and `agent.rs`; `registry.rs` (`SuggestionDef` has `deny_unknown_fields`) and `spec/schemas/registry.json`; `spec/schemas/client-event.json` and the `status` text of `server-event.json`; the gRPC proto and `convert.rs`; `typescript/cleverhans-react` (`session.ts`, `context.tsx`) and `cleverhans-ui` (`suggest.tsx`); new vectors; `cleverhans-evals` (a case with `suggestion_id` refuses `utterance` today); SPEC sections 2, 4.5, 5, 6.2 and 6.3. Sections 2 and 4.5 say "without a user utterance" and "without the user typing anything": those sentences change, and section 6.3 gets the new causes of `failed`.

**Compatible.** A new optional field (section 13). See "Old servers" below.

## 2. Params and values say a list or an object

**Today.** `ValueType` is `"string"`, `"integer"`, `"number"`, `"boolean"`, `{"string_enum": [...]}` or `"json"`. For `json` the model gets the schema `{}`.

**Change.** Two more alternatives, in the same encoding, for action params, slots and point values:

```json
{ "list": { "items": "string", "max_items": 5 } }
{ "object": { "fields": [ { "name": "thin", "type": { "list": { "items": "integer" } }, "required": true } ] } }
```

`check` and `json_schema` follow the nesting. The core needs no JSON Schema validator.

Invariant 6 holds as it is: a list of names from the user's words is intent, which the app resolves. A list of record IDs stays forbidden. The type cannot enforce that; the rule is on what an app registers, as today. The spec text of section 4.2 says so again beside the new type.

**Touches.** `registry.rs`, `spec/schemas/registry.json`, the three codegen maps (`cleverhans-codegen/src/ts.rs`, `py.rs`, `rs.rs`), SPEC section 4.

**Compatible.** A new alternative of `ValueType` is additive under the schema growth rule (section 13). A registry that uses it does not load in 0.3.

## 3. A point can refuse with a reason

**Today.** The model refuses in prose. At a point, the prose is in `SuggestionResult.note` with `status: none`. A frontend cannot tell "names no record" from "not possible" and cannot word the message itself. Without its reasoning, a small model does not refuse in prose: it bends the line into a tool call.

**Change.** A point can declare its refusal reasons, whether it yields actions or a value:

```json
"refusals": ["no_record", "no_amount", "someone_else", "not_possible"]
```

- The agent then offers the model one more tool, which takes one `reason` from that list. The tool's ID is reserved by the framework: a registry that registers the same ID does not load. An empty list does not load.
- A refusal closes the request with `status: none` and the new optional field `reason`. The result then carries no `note`: the model's prose is dropped.
- A proposal or a value that passed validation in the same answer wins: the status is `suggested`, as today.
- A refusal beside a proposal that failed validation closes the request as a refusal. There is no repair round.
- A reason outside the list is a validation failure that the model can repair, as an invalid param is.
- A frontend that gets a `reason` shows its own words for it.

**The app refuses in the same way.** Section 4.2 gives the app the last word on a record: its dry-run finds it, or finds none, or finds several. Today a dry-run can only reject with a text. At a point with `refusals`, a rejection can carry a `reason` from the point's list, and a short list of `labels` (for example the names of the records that fit):

- The request closes with `status: none`, the `reason` and the `labels`. There is no repair round and no further model call.
- The reason and the labels go to the frontend. The model does not see them, the history does not get them, and the telemetry logs the reason only.
- The labels are bounded: at most 8, each at most 120 characters. More, or a reason outside the list, closes the request with `failed`.
- In a chat turn a rejection is a text, as today.

**Touches.** `registry.rs`, `registry.json`, `agent.rs` (`SuggestionTurn`), `envelope.rs`, `spec/schemas/server-event.json`, the proto and `convert.rs`, `session.ts`, `context.tsx` (`SuggestionHandle` has `note` and no `reason`), `cleverhans-ui` (`suggest.tsx`, which needs a way to take the app's words), the telemetry of a suggestion result, new vectors, SPEC sections 4.5, 5 and 6.3. For the app's refusal also: the dry-run seam in `seams.rs`, `validation.rs`, `error.rs`, the webhook's `dry_run.response.json`, and SPEC sections 7.1, 9.2 and 14.5.

**Compatible.** A new optional registry field, two new optional fields of `SuggestionResult`, and new optional fields of the webhook's `dry_run` answer. In Rust, the dry-run seam's rejection gets a new shape.

## 4. Model settings for one point

**Today.** `CompletionRequest` is messages and tools. The OpenAI-compatible provider sends model, messages, stream and tools, and a test pins that it sends nothing else (`sends_no_tool_choice_sampling_or_token_cap`). So a server's default applies to each call. For a model that reasons by default, each call pays for the reasoning.

**Change.** A point can state what its call needs, in words that no provider owns:

```json
"model": { "reasoning": "off" }
```

- `CompletionRequest` gets `options`, with `reasoning: default | off`.
- Each provider maps it. The OpenAI-compatible provider cannot know one field for every server, so `OpenAiConfig` gets the body fields to add when reasoning is off (for vLLM: `chat_template_kwargs: {"enable_thinking": false}`). The Ollama provider gets the same kind of mapping. The Anthropic provider sends no thinking field today, so with a model that does not think by default, `off` changes nothing there. A model that thinks by default needs a mapping.
- A provider without a mapping ignores the option. It is a wish about cost and time, not about safety.

**Touches.** `seams.rs`, `agent.rs` (`turn_request`), the three providers and the pinned test, `registry.rs`, `registry.json`, `crates/cleverhans/src/llm.rs`, `crates/cleverhans-serve/src/config.rs` (`LlmSection` has `deny_unknown_fields` and builds `LlmSpec::OpenAi` field by field), SPEC sections 4.5 and 9.4. The Node and Python bindings need no change: a custom provider there gets the request as JSON.

**Compatible.** Additive on the wire and in the registry. Without the option, a request is as it is today. In Rust, a new field of `CompletionRequest` and `OpenAiConfig` breaks a struct literal, which a minor release before 1.0 may do.

## 5. The context on the request

**Today.** A session holds one context. A request for a point about another record must first change the session's context, which also changes the context of the chat's next proposal. The app in the pilot opens one more session for each point to avoid that, and the HTTP binding's default cap of five sessions for one owner then lets two browser tabs evict each other.

**Change.** `RequestSuggestion` gets an optional `context`. When it is there, the request's views and context-sourced params use it, the model's context summary shows it, and the session's context does not change. The point's own `views` are read, as today; the `views` of the request's context are not.

One rule needs a decision. A proposal is validated again at confirm time against the current context (section 7.3, invariant 8). For a proposal of a request with its own context, "current" must be that context, kept with the proposal on the server. A `ContextUpdate` of the session with a new route then does not expire it (today `handle_context_update` expires every pending proposal on a route change). It ends by a confirm, a reject, the confirm-time check, or the end of the session.

To settle in the change's own PR: what `context_seq` such a proposal carries (section 6.4).

**Touches.** `envelope.rs`, `client-event.json`, `agent.rs` (`read_view`, `turn_request`, `propose`, `handle_context_update`, `execute_confirmed`), `proposal.rs`, the proto and `convert.rs`, `session.ts`, `context.tsx`, `suggest.tsx`, new vectors, SPEC sections 4.4, 5, 6.2, 6.4, 7.3 and 7.4.

**Compatible.** A new optional field. See "Old servers" below.

## 6. A confirm holds what the card showed

**Today.** At a confirm the pipeline of section 7.1 runs again, and the proposal expires when its params are no longer the same (section 7.3). The new preview is not compared with the one the user saw.

That is enough while the params name the record. It is not enough when the app resolves the record from intent (section 4.2): the params are the user's words, which do not change, and the record they resolve to can. A confirm can then write to another record than the card showed.

**Change.** An action can ask for it in the registry:

```json
"confirm": { "same_preview": true }
```

For such an action, the confirm-time check compares the new preview with the proposal's. A difference expires the proposal, with the reason "preview changed". Nothing executes.

An app that uses it keeps its preview free of what changes by itself, such as a time of day.

**Touches.** `registry.rs`, `registry.json`, `agent.rs` (`execute_confirmed`), new vectors, SPEC sections 4, 7.3 and 12 (invariant 8 names the preview).

**Compatible.** A new optional registry field. Without it, a confirm is as it is today.

## 7. Evals that check a proposal

**Today.** A suggestion case checks the status, a value, and action IDs as a subset. It cannot check the params of a proposal. Each case runs once. The report has no times.

**Change.** A case can carry `input`, the expected params of each proposal (a subset match), an expected refusal `reason`, and `runs`. The report says for each case how many runs passed, and the median and the longest time of a call.

**Touches.** `crates/cleverhans-evals/src/lib.rs` and its `README.md`, the integration skill's text on cases, and `crates/cleverhans-demo/src/main.rs`, which prints the report.

## Old servers

Changes 1 and 5 add a field to a client message. A server of 0.3 ignores a field it does not know, without a word, and a client cannot ask a server for its version.

- **`input`.** A point that takes input is in the registry with its `input` entry, and a server of 0.3 does not load that registry. So against an old server the point is not registered, and the request closes with `failed`.
- **`context`.** Nothing in the registry marks it. An old server builds the proposal from the session's context: a proposal about another record than the point shows. The card shows the record before the confirm, but the spec does not lean on that.

So the rule is on the order of a deployment: an app updates its server before its frontend sends `context` on a request. Open: whether a server states its spec version to the client, so that a client can refuse instead.

Every change of the envelope or the registry also touches `crates/cleverhans-core/tests/spec_schemas.rs` (the examples that hold the types and the schemas together) and the generated `typescript/cleverhans-react/src/generated/envelope.ts` (`pnpm codegen:check`).

## 8. Later: the user picks

With change 3 the app can say "these three fit", and the frontend shows the labels. The user must then write the line again. In a chat turn there is no such path at all: the model rewords the rejection's text.

A later release adds the pick:

- A param the app resolves from the user's words gets a resolver, registered as a handler is.
- The resolver answers one record, several candidates, or none.
- Several candidates go to the frontend as labels, as in change 3. They do not go to the model, so the model still sees no record ID (invariant 6).
- The frontend sends the user's pick in a new client message. The framework fills the param from it and goes on with validation. No second model call.

It touches the errors, the validation pipeline, both event schemas, the proto, the webhook contract and the client. It is the largest change, so it is not part of 0.4. Until then an app shows the labels as text.

## Not proposed

- **Changes to the chat loop** (one answer for a turn, the language of a failure note). They matter less when an app's main form is the point.
- **A read that the model asks for.** Invariant 15 stays.

## Security invariants

| Change | Invariant | Holds because |
|---|---|---|
| 1 | 5 | The input is the user's own text, as an utterance is. It fills no context-sourced param. |
| 2 | 6, 10, 18 | The rule against record IDs is on what an app registers, as today; the type does not enforce it. A slot and a point's value are still checked against the declared type, now with its nesting. |
| 3 | 2, 6 | The reasons are a closed list from the registry, and the tool's ID is the framework's own. The app's labels go to the frontend and never to the model. |
| 4 | none | It changes what a call costs, not what the model may do. |
| 5 | 5, 8, 16 | The request's context comes from the app, as a `ContextUpdate` does, and never from the model. A view is still read under the principal, with authorization at each read. The proposal keeps the context it was validated with, on the server; the client cannot change it after. |
| 6 | 8 | It adds a cause of `expired` and takes none away. |
| 7 | none | Tests only. |
