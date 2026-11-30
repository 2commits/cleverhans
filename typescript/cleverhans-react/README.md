# @cleverhans/react

Headless React frontend for
[CleverHans](https://github.com/2commits/cleverhans) — session store, hooks,
block router, proposal primitives, and the WebSocket transport. No styles,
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

SSR-safe: without a `WebSocket` global the transport is inert, and the
build carries `"use client"`. Generate `BlockSlotsMap`/`ActionParamsMap`
from your registry with `npx cleverhans-codegen` (ships with
`@cleverhans/node`).
