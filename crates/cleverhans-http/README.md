# cleverhans-http

HTTP + NDJSON transport binding for the
[CleverHans](https://github.com/2commits/cleverhans) envelope, as an axum
router. Each client message is one `POST`; the server messages it produces
stream back as newline-delimited JSON. Use it when the browser reaches your
backend through a server-side proxy that forwards plain HTTP and cannot
carry a WebSocket upgrade, or when every request must be authenticated on
its own. `@cleverhans/react`'s `createHttpTransport` speaks it.

```rust,ignore
use cleverhans_http::HttpBinding;

let app = Router::new()
    .merge(
        HttpBinding::from_extension(agent, |user: &MyUser| user.id.clone())
            .router("/api/assistant"),
    )
    .layer(my_auth_layer); // inserts MyUser on every request
```

- `POST /api/assistant/sessions` with the `init` message: `201
  {"session_id": "…"}`, or `400` with the agent's `error`.
- `POST /api/assistant/sessions/{session_id}/events` with one message: `200`,
  `application/x-ndjson`, one server message per line; `404` when the
  session is unknown, expired, ended or someone else's.

The principal is read from every request: `from_extension` (your
middleware), `new` with a `PrincipalExtractor` (the WebSocket binding's
trait), or `new_async` with an `AsyncPrincipalExtractor`. The second
argument, the owner key, tells whose session a principal opens: return a
stable identity such as the user ID, never a token. A request with another
owner key gets `404`; otherwise its principal replaces the session's
principal before the message is handled.

Sessions live in memory in this process: route one session's requests to
one backend instance. Defaults: 30 minutes idle expiry (`idle_timeout`), 5
sessions per owner, the least recently used one removed for a sixth
(`max_sessions_per_owner`), 10 000 sessions in total, then `503`
(`max_sessions`), 64 KiB per request body (`body_limit`). The store holds
the principal value and the owner key: give your principal type no token
the app does not need after authentication.

Messages of one session are handled one at a time, in arrival order; a
message runs to completion even when the client goes away. The protocol
rules per message come from
[`cleverhans-ws-core`](https://crates.io/crates/cleverhans-ws-core)'s
`FramePump`, the same as the WebSocket binding's. The wire is specified in
spec §11.
