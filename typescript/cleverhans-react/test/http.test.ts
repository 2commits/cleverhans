// @vitest-environment node
import { describe, expect, it } from "vitest";

import type { ClientEvent, ServerEvent } from "../src/envelope";
import {
  HTTP_SESSION_ENDED,
  HTTP_TRANSPORT_ERROR,
  createHttpTransport,
  type FetchLike,
  type HttpTransportOptions,
} from "../src/http";
import { AgentSession } from "../src/session";

interface Call {
  url: string;
  init: RequestInit;
  body: { type: string } & Record<string, unknown>;
  respond: (response: Response) => void;
  fail: (error: unknown) => void;
}

/** A `fetch` that records each call and answers when the test says so. */
function fakeFetch() {
  const calls: Call[] = [];
  const fetch: FetchLike = (url, init) =>
    new Promise<Response>((respond, fail) => {
      calls.push({ url, init, body: JSON.parse(String(init.body)), respond, fail });
    });
  return { calls, fetch };
}

/** An NDJSON answer whose bytes the test pushes one chunk at a time. */
function streamedAnswer() {
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      controller = c;
    },
  });
  return {
    response: new Response(body, {
      status: 200,
      headers: { "content-type": "application/x-ndjson" },
    }),
    push(chunk: string | Uint8Array) {
      controller.enqueue(typeof chunk === "string" ? new TextEncoder().encode(chunk) : chunk);
    },
    end() {
      controller.close();
    },
  };
}

function ndjson(...messages: object[]): Response {
  return new Response(messages.map((message) => `${JSON.stringify(message)}\n`).join(""), {
    status: 200,
    headers: { "content-type": "application/x-ndjson" },
  });
}

function created(sessionId = "s-1"): Response {
  return new Response(JSON.stringify({ session_id: sessionId }), {
    status: 201,
    headers: { "content-type": "application/json" },
  });
}

/** Lets pending promises, stream reads and timers of zero run. */
async function settle(): Promise<void> {
  for (let i = 0; i < 10; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

const INIT: ClientEvent = { type: "init", spec_version: "0.1.0-draft", context: { route: "/" } };
const HELLO: ClientEvent = { type: "user_message", text: "hi", client_msg_id: "c-1" };

function openTransport(extra: Partial<HttpTransportOptions> = {}) {
  const { calls, fetch } = fakeFetch();
  const transport = createHttpTransport({ baseUrl: "/api/assistant/", fetch, ...extra });
  const received: ServerEvent[] = [];
  transport.subscribe((event) => received.push(event));
  return { calls, transport, received };
}

describe("createHttpTransport", () => {
  it("opens the session with init, then posts later messages to its events route", async () => {
    let token = 0;
    const { calls, transport } = openTransport({
      credentials: "include",
      headers: () => {
        token += 1;
        return { authorization: `Bearer t-${token}` };
      },
    });

    transport.send(INIT);
    await settle();
    calls[0]?.respond(created("abc/1"));
    await settle();
    transport.send(HELLO);
    await settle();

    expect(calls.map((call) => [call.url, call.init.method, call.body.type])).toEqual([
      ["/api/assistant/sessions", "POST", "init"],
      ["/api/assistant/sessions/abc%2F1/events", "POST", "user_message"],
    ]);
    const headers = calls.map((call) => new Headers(call.init.headers));
    expect(headers.map((h) => h.get("content-type"))).toEqual([
      "application/json",
      "application/json",
    ]);
    expect(headers.map((h) => h.get("authorization"))).toEqual(["Bearer t-1", "Bearer t-2"]);
    expect(calls.map((call) => call.init.credentials)).toEqual(["include", "include"]);
  });

  it("emits each answer line as it arrives, also when a chunk splits a line or a character", async () => {
    const { calls, transport, received } = openTransport();
    transport.send(INIT);
    await settle();
    calls[0]?.respond(created());
    await settle();
    transport.send(HELLO);
    await settle();
    const answer = streamedAnswer();
    calls[1]?.respond(answer.response);

    const first = `${JSON.stringify({ type: "chat_message", msg_id: "m1", text: "Grüße", done: false })}\n`;
    const bytes = new TextEncoder().encode(first);
    const split = bytes.indexOf(0xc3) + 1; // inside the two bytes of "ü"
    answer.push(bytes.slice(0, split));
    await settle();
    expect(received).toEqual([]);
    answer.push(bytes.slice(split));
    await settle();
    expect(received).toEqual([
      { type: "chat_message", msg_id: "m1", text: "Grüße", done: false },
    ]);

    const second = JSON.stringify({ type: "chat_message", msg_id: "m1", text: "Grüße.", done: true });
    answer.push(second.slice(0, 20));
    await settle();
    expect(received).toHaveLength(1);
    answer.push(`${second.slice(20)}\n{"type":"frobnicate","level":3}`);
    answer.end();
    await settle();

    expect(received.slice(1)).toEqual([
      { type: "chat_message", msg_id: "m1", text: "Grüße.", done: true },
      { type: "frobnicate", level: 3 },
    ]);
  });

  it("sends one message at a time, in order, however fast they are sent", async () => {
    const { calls, transport, received } = openTransport();

    transport.send(INIT);
    transport.send(HELLO);
    transport.send({ type: "context_update", context: { route: "/a" }, context_seq: 1 });
    transport.send({ type: "confirm_action", proposal_id: "prop-1" });
    await settle();
    expect(calls).toHaveLength(1);
    calls[0]?.respond(created());
    await settle();
    expect(calls).toHaveLength(2);
    const slow = streamedAnswer();
    calls[1]?.respond(slow.response);
    slow.push(`${JSON.stringify({ type: "chat_message", msg_id: "m1", text: "ok", done: true })}\n`);
    await settle();
    expect(calls).toHaveLength(2); // the answer has not ended yet
    slow.end();
    await settle();
    calls[2]?.respond(ndjson());
    await settle();
    calls[3]?.respond(ndjson({ type: "proposal_state_changed", proposal_id: "prop-1", state: "executed" }));
    await settle();

    expect(calls.map((call) => call.body.type)).toEqual([
      "init",
      "user_message",
      "context_update",
      "confirm_action",
    ]);
    expect(received.map((event) => event.type)).toEqual(["chat_message", "proposal_state_changed"]);
  });

  it("emits the error a 400 answer to init carries, and ends the session", async () => {
    const { calls, transport, received } = openTransport();
    const refusal = {
      type: "error",
      code: "unsupported_spec_version",
      message: "client speaks `9.9`",
      recoverable: false,
    };

    transport.send(INIT);
    transport.send(HELLO);
    await settle();
    calls[0]?.respond(new Response(JSON.stringify(refusal), { status: 400 }));
    await settle();
    transport.send(HELLO);
    await settle();

    expect(calls).toHaveLength(1);
    expect(received).toEqual([
      refusal,
      {
        type: "error",
        code: HTTP_SESSION_ENDED,
        message: "the session has ended",
        recoverable: false,
      },
    ]);
  });

  it("turns a 404 into a non-recoverable session_ended error", async () => {
    const { calls, transport, received } = openTransport();
    transport.send(INIT);
    await settle();
    calls[0]?.respond(created());
    await settle();

    transport.send(HELLO);
    await settle();
    calls[1]?.respond(new Response(null, { status: 404 }));
    await settle();

    expect(received).toEqual([
      {
        type: "error",
        code: HTTP_SESSION_ENDED,
        message: "the server no longer has this session",
        recoverable: false,
      },
    ]);
  });

  it("turns a network failure into a non-recoverable transport_error", async () => {
    const reported: unknown[] = [];
    const { calls, transport, received } = openTransport({
      onTransportError: (error) => reported.push(error),
    });

    transport.send(INIT);
    transport.send(HELLO);
    await settle();
    calls[0]?.fail(new TypeError("Failed to fetch"));
    await settle();

    expect(calls).toHaveLength(1);
    expect(received).toEqual([
      { type: "error", code: HTTP_TRANSPORT_ERROR, message: "Failed to fetch", recoverable: false },
    ]);
    expect(reported).toHaveLength(1);
  });

  it("turns any other status into a non-recoverable transport_error", async () => {
    const { calls, transport, received } = openTransport();
    transport.send(INIT);
    await settle();
    calls[0]?.respond(created());
    await settle();

    transport.send(HELLO);
    await settle();
    calls[1]?.respond(new Response(null, { status: 401 }));
    await settle();

    expect(received).toEqual([
      { type: "error", code: HTTP_TRANSPORT_ERROR, message: "HTTP 401", recoverable: false },
    ]);
  });

  it("ends the session after a non-recoverable error in an answer", async () => {
    const { calls, transport, received } = openTransport();
    transport.send(INIT);
    await settle();
    calls[0]?.respond(created());
    await settle();
    transport.send(INIT);
    await settle();
    calls[1]?.respond(
      ndjson({ type: "error", code: "unsupported_spec_version", message: "", recoverable: false }),
    );
    await settle();

    transport.send(HELLO);
    await settle();

    expect(calls).toHaveLength(2);
    expect(received.map((event) => (event.type === "error" ? event.code : event.type))).toEqual([
      "unsupported_spec_version",
      HTTP_SESSION_ENDED,
    ]);
  });

  it("emits nothing and sends nothing after close", async () => {
    const { calls, transport, received } = openTransport();
    transport.send(INIT);
    await settle();

    transport.close();
    calls[0]?.respond(created());
    transport.send(HELLO);
    await settle();

    expect(calls).toHaveLength(1);
    expect(calls[0]?.init.signal?.aborted).toBe(true);
    expect(received).toEqual([]);
  });

  it("lets the session fail its pending suggestions when the server drops the session", async () => {
    const { calls, fetch } = fakeFetch();
    const session = new AgentSession(createHttpTransport({ baseUrl: "/api/assistant", fetch }), {
      context: { route: "/" },
      suggestionTimeoutMs: null,
    });
    await settle();
    calls[0]?.respond(created());
    await settle();

    session.requestSuggestion("note.title.suggest");
    await settle();
    calls[1]?.respond(new Response(null, { status: 404 }));
    await settle();

    const snapshot = session.getSnapshot();
    expect(snapshot.lastError).toEqual({
      code: HTTP_SESSION_ENDED,
      message: "the server no longer has this session",
      recoverable: false,
    });
    expect(snapshot.suggestions.map((view) => view.status)).toEqual(["failed"]);
    session.dispose();
  });
});
