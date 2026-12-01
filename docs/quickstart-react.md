# React quickstart

```sh
npm install @cleverhans/react @cleverhans/ui   # ui is optional
```

## Styled path (10 minutes)

```tsx
import { AgentSession, createWebSocketTransport } from "@cleverhans/react";
import { FloatingChat } from "@cleverhans/ui";
import "@cleverhans/ui/styles.css";

const session = new AgentSession(
  createWebSocketTransport("wss://your-app/agent"),
  { context: { route: "/documents", selected_record_id: null, view_type: "list" } },
);

export function App() {
  return (
    <>
      <YourApp />
      <FloatingChat session={session} />
    </>
  );
}
```

Create the session once (`useMemo` / module scope); the app owns its
lifetime. Auth rides your transport (cookie, WS subprotocol token, ticket
URL) — the envelope never carries credentials. A browser cannot set headers
on a WebSocket, so a token often goes in `protocols`:
`createWebSocketTransport(url, { protocols: [token] })` offers
`cleverhans.v0.1` (exported as `SUBPROTOCOL`) first and your values after
it; the server selects `cleverhans.v0.1` and its principal extractor reads
the token from the `Sec-WebSocket-Protocol` header. Without `protocols` the
transport offers no subprotocol.

When the server ends the session after a non-recoverable `error`
(`init_required`, `unsupported_spec_version`; `recoverable: false`), it
closes the socket with code `1008` and the error code as the reason;
`session.getSnapshot().lastError` holds the error. Open a new session to
continue.

**Behind a proxy that forwards plain HTTP.** When the browser cannot open a
WebSocket to your backend (a server-side proxy that forwards requests but
not upgrades), or every request must carry a fresh token, use the HTTP
transport with the backend's HTTP + NDJSON binding
([Rust quickstart](quickstart-rust.md#behind-a-proxy-that-forwards-plain-http)):

```tsx
import { AgentSession, createHttpTransport } from "@cleverhans/react";

const session = new AgentSession(
  createHttpTransport({ baseUrl: "/api/assistant" }),
  { context: { route: "/documents", selected_record_id: null, view_type: "list" } },
);
```

It posts `init` to `/api/assistant/sessions`, then each message to
`/api/assistant/sessions/{id}/events`, one at a time and in order, and hands
each line of the streamed answer to the session as it arrives. Options:
`fetch`, `headers` (an object, or a function called before every request,
for a refreshed token), `credentials`, `onTransportError`. When the session
cannot go on, the session gets an `error` with `recoverable: false`: the
server's own, `session_ended` when the server answers `404` (the session
expired, ended or was replaced), or `transport_error` for a network failure
or another status. These two codes come from the transport, not the server.
Open a new session to continue.

**Keep context synced with navigation.** The agent targets whatever the
context says the user is standing on, and navigating expires pending
proposals:

```tsx
useEffect(() => {
  session.updateContext({ route: `/documents/${id}`, selected_record_id: id, view_type: "detail" });
}, [session, id]);
```

## Headless path (your own UI)

```tsx
import { AgentProvider, BlockRouter, PendingProposals, useAgentSession } from "@cleverhans/react";
import type { BlockSlotsMap } from "./generated/registry"; // npx cleverhans-codegen

const components: BlockComponents<BlockSlotsMap> = { confirm: MyConfirmCard };

<AgentProvider session={session}>
  <PendingProposals components={components} />
</AgentProvider>;
```

The envelope types (`ActionProposal`, `DryRunPreview`, `ServerEvent`, …) are
generated from the JSON Schemas in [`spec/schemas/`](../spec/schemas/README.md).
A proposal carries `type: "action_proposal"`, and every `DryRunPreview` field
is optional: render an absent `affected_count` as 0.

`useAgentSession()` gives `{ snapshot, sendMessage, updateContext, confirm,
reject }`; `confirm(id)` / `reject(id, reason?)` are the only proposal writes
a frontend can perform. Executed results arrive as proposal state changes —
fold `snapshot.proposals` into app state as a pure derivation (see
[`typescript/playground/src/App.tsx`](../typescript/playground/src/App.tsx)).

SSR: both packages ship `"use client"`, and the WebSocket transport is inert
when no `WebSocket` global exists, so server renders are safe. Theme the ui
package via the `--ch-*` custom properties in `styles.css`.
