/**
 * HTTP + NDJSON binding of the envelope (spec §11): one HTTP request per
 * client message, the answer streamed back as newline-delimited JSON. Use it
 * where a WebSocket cannot go — a server-side proxy that forwards plain HTTP
 * requests and cannot carry an upgrade — or where every request must carry
 * a fresh credential. The JSON shapes are exactly those of the WebSocket
 * binding.
 *
 * - The first message (`init`, which `AgentSession` always sends first) is
 *   `POST {baseUrl}/sessions`; the answer `201 {"session_id": …}` opens the
 *   session.
 * - Every later message is `POST {baseUrl}/sessions/{id}/events`; each line
 *   of the `200` answer is one server message, delivered as it arrives.
 * - Messages go one at a time, in order: the next request starts after the
 *   previous answer has ended, as the binding expects.
 *
 * When the session can no longer carry messages, the transport delivers one
 * `error` with `recoverable: false`, so `AgentSession` treats the session as
 * over (pending suggestions fail, `lastError` is set):
 *
 * - the server's own `error`, from a `400` answer to `init` or from an
 *   answer line;
 * - {@link HTTP_SESSION_ENDED} (`session_ended`) when the server answers
 *   `404`: the session expired, ended, or was replaced by a newer one;
 * - {@link HTTP_TRANSPORT_ERROR} (`transport_error`) for a network failure,
 *   any other status (`401`, `413`, `503`, …), or an answer that breaks off.
 *
 * Every message sent after that is answered with a `session_ended` error.
 * These two codes are made by this transport; the server never sends them.
 */

import type { AgentTransport, ClientEvent, ErrorMessage, ServerEvent } from "./envelope";
import type { ClosableTransport } from "./websocket";

/** Client-side `error` code: the server no longer has the session (`404`). */
export const HTTP_SESSION_ENDED = "session_ended";

/**
 * Client-side `error` code: a network failure, an unexpected status, or an
 * answer that could not be read.
 */
export const HTTP_TRANSPORT_ERROR = "transport_error";

/** The `fetch` signature the transport calls. */
export type FetchLike = (input: string, init: RequestInit) => Promise<Response>;

/** Options for {@link createHttpTransport}. */
export interface HttpTransportOptions {
  /**
   * Where the binding's routes are mounted, e.g. `/api/assistant`: the
   * transport posts to `{baseUrl}/sessions` and
   * `{baseUrl}/sessions/{id}/events`. A trailing `/` is ignored.
   */
  baseUrl: string;
  /** Injectable `fetch` for tests and non-browser runtimes. */
  fetch?: FetchLike;
  /**
   * Extra request headers. A function is called before every request, so it
   * can return a freshly refreshed token.
   */
  headers?: HeadersInit | (() => HeadersInit | Promise<HeadersInit>);
  /** Passed to `fetch` as is (`"include"` sends cookies cross-origin). */
  credentials?: RequestCredentials;
  /** Called for answer lines that fail to parse and for failed requests. */
  onTransportError?: (error: unknown) => void;
}

function isErrorMessage(value: unknown): value is ErrorMessage {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const message = value as Record<string, unknown>;
  return (
    message.type === "error" &&
    typeof message.code === "string" &&
    typeof message.message === "string" &&
    typeof message.recoverable === "boolean"
  );
}

/**
 * Opens an envelope session over HTTP requests. Nothing is sent until the
 * first message; messages sent before the session exists wait in order.
 *
 * Under SSR (no `window` and no injected `fetch`) it returns an inert
 * transport, as {@link createWebSocketTransport} does, so a session
 * constructed during a server render is safe.
 */
export function createHttpTransport(options: HttpTransportOptions): ClosableTransport {
  if (options.fetch === undefined && typeof window === "undefined") {
    return {
      send() {},
      subscribe() {
        return () => {};
      },
      close() {},
    };
  }
  const base = options.baseUrl.replace(/\/+$/, "");
  const doFetch: FetchLike = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
  const handlers = new Set<(event: ServerEvent) => void>();
  const queue: ClientEvent[] = [];
  const aborter = new AbortController();
  let sessionId: string | null = null;
  let ended = false;
  let closed = false;
  let draining = false;

  const emit = (event: ServerEvent): void => {
    if (closed) {
      return;
    }
    for (const handler of [...handlers]) {
      handler(event);
    }
  };

  /** Ends the session with a client-side error, once. */
  const end = (code: string, message: string): void => {
    if (ended) {
      return;
    }
    ended = true;
    queue.length = 0;
    emit({ type: "error", code, message, recoverable: false });
  };

  const fail = (error: unknown): void => {
    if (closed) {
      return;
    }
    options.onTransportError?.(error);
    end(HTTP_TRANSPORT_ERROR, error instanceof Error ? error.message : String(error));
  };

  const post = async (url: string, event: ClientEvent, accept: string): Promise<Response> => {
    const extra =
      typeof options.headers === "function" ? await options.headers() : options.headers;
    const headers = new Headers(extra);
    headers.set("content-type", "application/json");
    headers.set("accept", accept);
    const init: RequestInit = {
      method: "POST",
      headers,
      body: JSON.stringify(event),
      signal: aborter.signal,
    };
    if (options.credentials !== undefined) {
      init.credentials = options.credentials;
    }
    return doFetch(url, init);
  };

  /** Delivers one server message; a non-recoverable error ends the session. */
  const deliver = (message: unknown): void => {
    const type = typeof message === "object" && message !== null
      ? (message as { type?: unknown }).type
      : undefined;
    if (typeof type !== "string") {
      options.onTransportError?.(new Error("an answer line is not a message"));
      return;
    }
    // Unknown types pass through; the session ignores them (spec §13).
    emit(message as ServerEvent);
    if (isErrorMessage(message) && !message.recoverable) {
      ended = true;
      queue.length = 0;
    }
  };

  const open = async (event: ClientEvent): Promise<void> => {
    const response = await post(`${base}/sessions`, event, "application/json");
    if (response.status === 201) {
      const body = (await response.json()) as { session_id?: unknown };
      if (typeof body.session_id !== "string" || body.session_id === "") {
        throw new Error("the session answer carries no session_id");
      }
      sessionId = body.session_id;
      return;
    }
    if (response.status === 400) {
      const body: unknown = await response.json();
      if (!isErrorMessage(body)) {
        throw new Error("HTTP 400 without an error message");
      }
      // A recoverable refusal (a malformed message) opens nothing; the
      // next message tries again.
      deliver(body);
      return;
    }
    throw new Error(`HTTP ${response.status}`);
  };

  const send = async (id: string, event: ClientEvent): Promise<void> => {
    const response = await post(
      `${base}/sessions/${encodeURIComponent(id)}/events`,
      event,
      "application/x-ndjson",
    );
    if (response.status === 404) {
      end(HTTP_SESSION_ENDED, "the server no longer has this session");
      return;
    }
    if (!response.ok) {
      throw new Error(`HTTP ${response.status}`);
    }
    await readLines(response, (line) => {
      let message: unknown;
      try {
        message = JSON.parse(line);
      } catch (error) {
        options.onTransportError?.(error);
        return;
      }
      deliver(message);
    });
  };

  /** Sends the queued messages one at a time, in order. */
  const drain = async (): Promise<void> => {
    if (draining) {
      return;
    }
    draining = true;
    try {
      while (queue.length > 0 && !ended && !closed) {
        const event = queue.shift() as ClientEvent;
        try {
          if (sessionId === null) {
            await open(event);
          } else {
            await send(sessionId, event);
          }
        } catch (error) {
          fail(error);
        }
      }
    } finally {
      draining = false;
    }
  };

  const transport: ClosableTransport & AgentTransport = {
    send(event) {
      if (closed) {
        return;
      }
      if (ended) {
        // Asynchronous, like every other answer.
        queueMicrotask(() => {
          emit({
            type: "error",
            code: HTTP_SESSION_ENDED,
            message: "the session has ended",
            recoverable: false,
          });
        });
        return;
      }
      queue.push(event);
      void drain();
    },
    subscribe(onEvent) {
      handlers.add(onEvent);
      return () => handlers.delete(onEvent);
    },
    close() {
      closed = true;
      queue.length = 0;
      aborter.abort();
    },
  };
  return transport;
}

/**
 * Calls `onLine` for every non-empty line of an NDJSON answer, as the bytes
 * arrive. A line or a character split across chunks is put back together.
 */
async function readLines(response: Response, onLine: (line: string) => void): Promise<void> {
  const emitLines = (text: string): string => {
    let rest = text;
    let newline = rest.indexOf("\n");
    while (newline !== -1) {
      const line = rest.slice(0, newline).trim();
      if (line !== "") {
        onLine(line);
      }
      rest = rest.slice(newline + 1);
      newline = rest.indexOf("\n");
    }
    return rest;
  };
  if (response.body === null) {
    emitLines(`${await response.text()}\n`);
    return;
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) {
      break;
    }
    buffer = emitLines(buffer + decoder.decode(value, { stream: true }));
  }
  emitLines(`${buffer}${decoder.decode()}\n`);
}
