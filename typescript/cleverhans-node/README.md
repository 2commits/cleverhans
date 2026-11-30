# @cleverhans/node

Host a [CleverHans](https://github.com/2commits/cleverhans) propose-only
agent from a Node.js backend. The agent never acts on your system: it
proposes actions from your closed registry; your handlers execute only
after explicit user confirmation, under the principal you bound to the
session. The validation pipeline and agent loop run in the shared Rust core
(prebuilt binaries per platform — no Rust toolchain needed).

```ts
import { Agent, bindAgentSocket } from "@cleverhans/node";
import { WebSocketServer } from "ws";

const agent = new Agent({
  registry: "registry.json",              // path, JSON string, or object
  handlers: { "doc.publish": publish },   // (params, principal) sync or async
  dryRuns: { "doc.publish": publishDryRun },
  viewReaders: { "doc.open": readOpenDoc }, // one per view, if any
  authorize,                              // null/true allow, string denies
  llm: { provider: "anthropic", api_key: process.env.ANTHROPIC_API_KEY },
});

new WebSocketServer({ port: 8788, path: "/agent" }).on("connection", (ws, request) => {
  const principal = authenticate(request); // your auth, before any frame
  ws.on("message", bindAgentSocket(agent, principal, ws));
});
```

- `bindAgentSocket(agent, principal, socket)` — the whole WS glue for any
  socket-shaped object (`ws`, uWS, Express/Fastify WS plugins). When a
  non-recoverable error ends the session (`init_required`,
  `unsupported_spec_version`) it closes the socket with code 1008 and the
  error code as the reason.
- Subprotocol: your server selects `SUBPROTOCOL` (`"cleverhans.v0.1"`) when
  the client offers it; `@cleverhans/react` offers it first whenever it is
  given `protocols`. `ws`'s `WebSocketServer` does this by default (it picks
  the first offered value).
- `session.handle(frame, onEvent)` — the lower-level per-frame pump; it
  resolves `true` once the session is over, and `session.closeCode` /
  `session.closeReason` say how to close.
- Throw `Rejected` from a handler to decline as a business rule.
- `llm` — the `anthropic`, `ollama` and `openai` providers take two optional
  timeouts in whole seconds: `timeout_secs`, the deadline of a whole
  completion (default 60), and `idle_timeout_secs`, the longest wait for the
  next piece of a streamed answer (default 30). The connect timeout is 10 s.
  A timeout that fires is a provider error: `llm_error` in a chat turn,
  `failed` for a suggestion.
- `viewReaders` — one reader per view ID (`ViewReader`: `(params,
  principal)`, sync or async), the app's own read path under the user's
  permissions. A view without a reader, or a reader for an ID that is not a
  view, fails construction. A reader that throws is a failed read: the view
  is not shown and nothing of the error reaches the model. See
  [Views and suggestion points](../../docs/views-and-suggestions.md).
- No mandate seam (spec §9.8) in this binding: view reads and proposals run
  under your `authorize` alone.
- `generateTypes(registry, target)` / `npx cleverhans-codegen` — registry →
  typed TS/Python/Rust modules, no Rust toolchain.
