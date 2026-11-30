# cleverhans-evals

Eval harness for
[CleverHans](https://github.com/2commits/cleverhans) registries. A case is an
utterance or a suggestion request in a context, and the result you expect.
The suite runs each case in a fresh session through the real agent loop
against your provider.

Usually consumed through the
[`cleverhans`](https://crates.io/crates/cleverhans) facade's `evals` feature:
`load_cases(json)` + `run_suite(&agent, &principal, cases)`, then print the
report. A case file is a JSON array of cases.

## Case format

Each case has a `name`, an optional `context` (the snapshot sent with `Init`)
and an `expected` result. It has exactly one of `utterance` (a chat turn) and
`suggestion_id` (a `RequestSuggestion` at that suggestion point).
`load_cases` refuses a case with both or neither, and a case whose
`expected.kind` does not fit its input. All text checks ignore case.

### `action`

The utterance gives a proposal of this action. Params are a subset match:
params the case does not list are not checked.

```json
{ "name": "rename the open document",
  "utterance": "rename this document to Q3 Roadmap",
  "context": { "route": "/documents/doc-1", "selected_record_id": "doc-1" },
  "expected": { "kind": "action", "action_id": "document.rename",
                "params": { "title": "Q3 Roadmap" } } }
```

### `decline`

The utterance gets an answer and no proposal.

```json
{ "name": "out-of-scope request declines",
  "utterance": "what's the weather in Oslo?",
  "expected": { "kind": "decline" } }
```

### `answer`

A question. The turn gives no proposal and no error, and the answer (the
text of the `done: true` chat messages) contains every `contains` string and
no `not_contains` string. Both lists are optional. Name the views the turn
reads in `context.views`.

```json
{ "name": "word count of the open note",
  "utterance": "how long is this note?",
  "context": { "route": "/notes/n-1", "selected_record_id": "n-1",
               "views": ["note.open"] },
  "expected": { "kind": "answer", "contains": ["120"],
                "not_contains": ["I don't know"] } }
```

### `suggestion`

A suggestion request. The `SuggestionResult` has this `status`
(`suggested`, `none` or `failed`). The optional `value` checks apply to the
value when it is a JSON string, else to its compact JSON text; `max_length`
counts characters. A `value` check fails when the result has no value. The
optional `action_ids` must all be among the actions the request proposed;
other proposals are allowed.

```json
{ "name": "short title for the open note",
  "suggestion_id": "note.title.suggest",
  "context": { "route": "/notes/n-1", "selected_record_id": "n-1" },
  "expected": { "kind": "suggestion", "status": "suggested",
                "value": { "contains": ["weekly"], "not_contains": ["untitled"],
                           "max_length": 40 } } }
```

At an action point, list the actions you expect instead of a value:

```json
{ "name": "tidy suggestion archives the note",
  "suggestion_id": "note.tidy.suggest",
  "context": { "route": "/notes/n-1", "selected_record_id": "n-1" },
  "expected": { "kind": "suggestion", "status": "suggested",
                "action_ids": ["note.archive"] } }
```

## Report

The report has one `[PASS]` or `[FAIL]` line per case. A failed case also
shows what was expected and what happened: the answer text, or the
suggestion's status, value, proposed action IDs and note. The last line is
`n/m passed (x%)`.

See `crates/cleverhans-demo/eval-cases.json` in the repo for a full file.
