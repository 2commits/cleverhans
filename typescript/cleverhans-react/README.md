# @cleverhans/react

Headless React frontend for
[CleverHans](https://github.com/2commits/cleverhans) — session store, hooks,
block router, proposal primitives, and the WebSocket and HTTP transports. No styles,
no components you didn't write; pair with
[`@cleverhans/ui`](https://www.npmjs.com/package/@cleverhans/ui) for the
styled 10-minute path.

```tsx
import { AgentProvider, AgentSession, createWebSocketTransport } from "@cleverhans/react";

const session = new AgentSession(
  createWebSocketTransport("wss://your-app/agent"),
  { context: { route: "/documents", selected_record_id: null } },
);

<AgentProvider session={session}>
  <YourChatSurface />
</AgentProvider>;
```

- `useAgentSession()` / `useAgentProposal(id)` — the live snapshot and
  per-proposal confirm/reject.
- `<BlockRouter components={...}>` — one component per registered block
  type; key it with your codegen'd `BlockSlotsMap` for typed slots.
- `session.updateContext(...)` — call on navigation; the agent always knows
  where the user is, and stale proposals expire. `context.views` names the
  registered views a chat turn reads.
- `useSuggestion(suggestionId)` — one suggestion point: `request()`,
  `pending`, `status` (`idle`, `pending`, `suggested`, `none`, `failed`),
  `value`, `note`, `proposals`, `dismiss()`. The library never applies a
  suggested value: your component puts it in its own field as a draft, and
  the user saves through your app's normal path. Proposals of an action
  suggestion carry `requestId`, are not anchored to a chat turn, and render
  with `<BlockRouter>` at the point. `session.requestSuggestion(id)` and
  `session.dismissSuggestion(requestId)` are the session-level calls.
- A suggestion request does not change `busy` (the chat's signal);
  `snapshot.suggesting` is the suggestions' own. The session keeps one view
  per suggestion point: a new request replaces it, `dismissSuggestion`
  removes it. A request without a result after `suggestionTimeoutMs`
  (default 60 s) becomes `failed`, and an `error` with `recoverable: false`
  fails every pending request.
- Transport auth is your app's (cookie, subprotocol token, ticket URL); the
  envelope never carries credentials. `createWebSocketTransport(url,
  { protocols: [token] })` offers the binding's subprotocol `cleverhans.v0.1`
  (`SUBPROTOCOL`) first and your values after it; without `protocols` it
  offers none.
- After an `error` with `recoverable: false` the server ends the session and
  closes the socket with code 1008 and the error code as the reason.

## HTTP transport

For a backend that mounts the HTTP + NDJSON binding (Rust:
`cleverhans::http::HttpBinding`), typically behind a server-side proxy that
forwards plain HTTP and cannot carry a WebSocket upgrade:

```ts
import { AgentSession, createHttpTransport } from "@cleverhans/react";

const session = new AgentSession(
  createHttpTransport({
    baseUrl: "/api/assistant",
    headers: async () => ({ authorization: `Bearer ${await currentToken()}` }), // optional
  }),
  { context: { route: "/documents", selected_record_id: null } },
);
```

- `init` goes to `POST {baseUrl}/sessions`, which answers the session ID;
  every later message to `POST {baseUrl}/sessions/{id}/events`, one at a
  time, in order. Each line of the streamed `application/x-ndjson` answer
  reaches the session as it arrives.
- Options: `baseUrl`, `fetch` (injectable), `headers` (an object, or a
  function called before every request), `credentials` (passed to `fetch`),
  `onTransportError`. `close()` aborts the request in flight.
- When the session cannot go on, the transport delivers an `error` with
  `recoverable: false`, so pending suggestions fail and `lastError` is set:
  the server's own error (a `400` answer to `init`, or an answer line);
  `session_ended` (`HTTP_SESSION_ENDED`) when the server answers `404`
  because the session expired, ended or was replaced; `transport_error`
  (`HTTP_TRANSPORT_ERROR`) for a network failure or another status. These two
  codes are the transport's own; the server never sends them. Every message
  sent after that gets a `session_ended` error. Open a new session to go on.

SSR-safe: without a `WebSocket` global the WebSocket transport is inert
(without a `window` and an injected `fetch`, the HTTP transport is), and the
build carries `"use client"`. Generate `BlockSlotsMap`/`ActionParamsMap`
from your registry with `npx cleverhans-codegen` (ships with
`@cleverhans/node`).
