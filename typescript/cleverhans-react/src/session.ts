/**
 * Framework-agnostic session state: one instance per envelope stream. Pure
 * stream/lifecycle logic — the escape hatch under `useAgentSession` (spec
 * §10 layer 1 lives on top of this).
 */

import {
  type ActionProposal,
  type AgentTransport,
  type AppContext,
  type ClientEvent,
  type ProposalLifecycleState,
  type ServerEvent,
  SPEC_VERSION,
} from "./envelope";

/** One transcript entry. */
export interface ChatEntry {
  id: string;
  role: "user" | "assistant";
  text: string;
}

/** A proposal as the frontend tracks it. */
export interface ProposalView {
  proposal: ActionProposal;
  /**
   * `"unknown"` = the wire carried a state this library doesn't recognize;
   * treated as terminal, rendered no further (spec §11).
   */
  state: ProposalLifecycleState | "unknown";
  /**
   * The user turn this proposal answered (transcript entry id), or `null`
   * when it arrived before any user turn or a suggestion request produced
   * it. Lets UIs keep receipts with the exchange that produced them.
   */
  turnId: string | null;
  /**
   * The `request_id` of the suggestion request that produced this proposal
   * (spec §6.3, §6.4), or `null` for a chat proposal. A proposal with a
   * `requestId` belongs at its suggestion point, not in the chat: it is
   * never anchored to a turn (`turnId` is `null`). Confirm, reject and
   * state changes work as for any other proposal.
   */
  requestId: string | null;
  /**
   * True between a sent confirm/reject and the server's answering state
   * change — the "agent is doing it" window.
   */
  working: boolean;
  reason?: string;
  result?: unknown;
}

/** Stream-level error surfaced by the agent. */
export interface SessionError {
  code: string;
  message: string;
  recoverable: boolean;
}

/**
 * What the agent is doing right now, from the client's point of view:
 * `"thinking"` between a sent user turn and the first server event,
 * `"streaming"` while an assistant message has unfinished deltas.
 */
export type SessionBusyState = "idle" | "thinking" | "streaming";

/**
 * Where a suggestion request stands: `"pending"` from the sent request
 * until its `suggestion_result`, then the result's status. A status this
 * library does not know is folded as `"none"` (spec §6.3).
 */
export type SuggestionStatus = "pending" | "suggested" | "none" | "failed";

/**
 * One suggestion request as the frontend tracks it (spec §4.5, §6.3). The
 * session keeps at most one view per suggestion point: a new request for a
 * point replaces the view of the earlier one, and
 * {@link AgentSession.dismissSuggestion} removes a view.
 */
export interface SuggestionView {
  /** The client-generated `request_id` the request carried. */
  requestId: string;
  /** The suggestion point the request named. */
  suggestionId: string;
  status: SuggestionStatus;
  /**
   * The suggested value, present only with `"suggested"` at a value point.
   * Library code never applies it: the app shows it to the user, who takes,
   * edits or discards it (spec §12, invariant 18).
   */
  value?: unknown;
  /**
   * The proposals that arrived with this `request_id`, in arrival order.
   * They are recorded as they arrive, before the result. Look them up in
   * {@link SessionSnapshot.proposals}.
   */
  proposalIds: readonly string[];
  /** The result's note: the model's words with `"none"`, the reason with `"failed"`. */
  note?: string;
}

/** Immutable snapshot for `useSyncExternalStore`. */
export interface SessionSnapshot {
  transcript: readonly ChatEntry[];
  /**
   * Every proposal seen this session, in arrival order: chat proposals and
   * those a suggestion request produced (`requestId` set).
   */
  proposals: readonly ProposalView[];
  /** Proposals awaiting a user decision (`validated`), chat and suggestion alike. */
  pending: readonly ProposalView[];
  /**
   * The chat's own signal. A suggestion request never changes it: neither
   * the request nor what it produces makes the chat look like it awaits a
   * reply.
   */
  busy: SessionBusyState;
  lastError: SessionError | null;
  /** The current view of each suggestion point that was asked, in request order. */
  suggestions: readonly SuggestionView[];
  /** True while at least one suggestion request is `"pending"`; the suggestions' own busy signal. */
  suggesting: boolean;
}

const KNOWN_STATES: ReadonlySet<string> = new Set([
  "validated",
  "confirmed",
  "executed",
  "rejected",
  "expired",
  "failed",
]);

/**
 * The `ServerEvent` types this library knows. The envelope grows by new
 * message types (spec §13), so an event of any other type is ignored
 * entirely: it changes no state, not even `busy`.
 */
const KNOWN_SERVER_TYPES: ReadonlySet<string> = new Set([
  "chat_message",
  "action_proposal",
  "proposal_state_changed",
  "error",
  "suggestion_result",
]);

/** The `SuggestionResult` statuses this library knows (spec §6.3). */
const KNOWN_SUGGESTION_STATUSES: ReadonlySet<string> = new Set(["suggested", "none", "failed"]);

const EMPTY: SessionSnapshot = {
  transcript: [],
  proposals: [],
  pending: [],
  busy: "idle",
  lastError: null,
  suggestions: [],
  suggesting: false,
};

/** Options for {@link AgentSession}. */
export interface AgentSessionOptions {
  /** Initial context snapshot, sent with `init`. */
  context: AppContext;
  /** Override the announced spec version (testing/negotiation). */
  specVersion?: string;
  /**
   * How long a proposal stays `working` without a server state change
   * before reverting to actionable (ms). Guards against a dropped confirm
   * leaving the card stuck "on it" forever. `null` disables the guard.
   * Default: 10 000.
   */
  workingTimeoutMs?: number | null;
  /**
   * How long a suggestion request stays `"pending"` without its
   * `suggestion_result` before it is resolved as `"failed"` (ms). The spec
   * promises one result per request, but a dropped connection never
   * delivers it, and the transport does not report closure to the session.
   * A result that arrives later still folds in. `null` disables the guard.
   * Default: 60 000.
   */
  suggestionTimeoutMs?: number | null;
}

const DEFAULT_WORKING_TIMEOUT_MS = 10_000;
const DEFAULT_SUGGESTION_TIMEOUT_MS = 60_000;

/**
 * Drives one envelope stream: sends client events, folds server events into
 * an immutable {@link SessionSnapshot}. Framework-owned even in headless
 * setups; components stay presentational and never see the stream.
 */
export class AgentSession {
  #transport: AgentTransport;
  #unsubscribe: () => void;
  #listeners = new Set<() => void>();
  #snapshot: SessionSnapshot = EMPTY;
  #order: string[] = [];
  #views = new Map<string, ProposalView>();
  #transcript: ChatEntry[] = [];
  #lastError: SessionError | null = null;
  #contextSeq = 0;
  #clientMsgCounter = 0;
  /** True from a sent user turn until the next server event. */
  #awaitingReply = false;
  /** Assistant msg_ids with deltas seen but no `done: true` yet. */
  #openStreams = new Set<string>();
  #workingTimeoutMs: number | null;
  #workingTimers = new Map<string, ReturnType<typeof setTimeout>>();
  #suggestionCounter = 0;
  /** Suggestion views by `request_id`, in request order (Map keeps insertion order). */
  #suggestions = new Map<string, SuggestionView>();
  /** The published list; rebuilt only when a suggestion view changed. */
  #suggestionList: readonly SuggestionView[] = [];
  #suggestionTimeoutMs: number | null;
  #suggestionTimers = new Map<string, ReturnType<typeof setTimeout>>();

  constructor(transport: AgentTransport, options: AgentSessionOptions) {
    this.#workingTimeoutMs = options.workingTimeoutMs ?? DEFAULT_WORKING_TIMEOUT_MS;
    this.#suggestionTimeoutMs =
      options.suggestionTimeoutMs === undefined
        ? DEFAULT_SUGGESTION_TIMEOUT_MS
        : options.suggestionTimeoutMs;
    this.#transport = transport;
    this.#unsubscribe = transport.subscribe((event) => {
      this.#onServerEvent(event);
    });
    this.#send({
      type: "init",
      spec_version: options.specVersion ?? SPEC_VERSION,
      context: options.context,
    });
  }

  /** Sends a user chat turn. */
  sendMessage(text: string): void {
    this.#clientMsgCounter += 1;
    const id = `c-${this.#clientMsgCounter}`;
    this.#transcript = [...this.#transcript, { id, role: "user", text }];
    this.#awaitingReply = true;
    this.#send({ type: "user_message", text, client_msg_id: id });
    this.#publish();
  }

  /** Replaces the context snapshot; the sequence number is managed here. */
  updateContext(context: AppContext): void {
    this.#contextSeq += 1;
    this.#send({ type: "context_update", context, context_seq: this.#contextSeq });
  }

  /**
   * Asks for a suggestion at a registered suggestion point (spec §4.5,
   * §6.2). Generates a session-unique `request_id`, records a `"pending"`
   * view, sends `request_suggestion` and returns the `request_id`. The view
   * replaces the earlier view of the same point, if any; a late result or
   * proposal for the replaced request no longer attaches to a view. Does
   * not change `busy`.
   */
  requestSuggestion(suggestionId: string): string {
    this.#suggestionCounter += 1;
    const requestId = `s-${this.#suggestionCounter}`;
    for (const [id, view] of this.#suggestions) {
      if (view.suggestionId === suggestionId) {
        this.#dropSuggestion(id);
      }
    }
    this.#suggestions.set(requestId, {
      requestId,
      suggestionId,
      status: "pending",
      proposalIds: [],
    });
    this.#suggestionsChanged();
    this.#startSuggestionTimer(requestId);
    this.#send({ type: "request_suggestion", suggestion_id: suggestionId, request_id: requestId });
    this.#publish();
    return requestId;
  }

  /**
   * Forgets the view of a suggestion request. A result or proposal that
   * arrives for it later attaches to no view; its proposals stay ordinary
   * proposals in {@link SessionSnapshot.proposals}.
   */
  dismissSuggestion(requestId: string): void {
    if (this.#dropSuggestion(requestId)) {
      this.#publish();
    }
  }

  #dropSuggestion(requestId: string): boolean {
    this.#clearSuggestionTimer(requestId);
    if (!this.#suggestions.delete(requestId)) {
      return false;
    }
    this.#suggestionsChanged();
    return true;
  }

  #setSuggestion(view: SuggestionView): void {
    this.#suggestions.set(view.requestId, view);
    this.#suggestionsChanged();
  }

  #suggestionsChanged(): void {
    this.#suggestionList = [...this.#suggestions.values()];
  }

  #startSuggestionTimer(requestId: string): void {
    if (this.#suggestionTimeoutMs === null) {
      return;
    }
    this.#suggestionTimers.set(
      requestId,
      setTimeout(() => {
        this.#suggestionTimers.delete(requestId);
        const view = this.#suggestions.get(requestId);
        // No result arrived: end the wait. A late result still folds in.
        if (view?.status === "pending") {
          this.#setSuggestion({ ...view, status: "failed" });
          this.#publish();
        }
      }, this.#suggestionTimeoutMs),
    );
  }

  #clearSuggestionTimer(requestId: string): void {
    const timer = this.#suggestionTimers.get(requestId);
    if (timer !== undefined) {
      clearTimeout(timer);
      this.#suggestionTimers.delete(requestId);
    }
  }

  /** Confirms a proposal — the user is the executor (spec §7.3). */
  confirm(proposalId: string): void {
    this.#markWorking(proposalId);
    this.#send({ type: "confirm_action", proposal_id: proposalId });
    this.#publish();
  }

  /** Declines a proposal; the reason flows back to the model. */
  reject(proposalId: string, reason?: string): void {
    this.#markWorking(proposalId);
    this.#send({ type: "reject_action", proposal_id: proposalId, reason: reason ?? null });
    this.#publish();
  }

  #markWorking(proposalId: string): void {
    const view = this.#views.get(proposalId);
    if (!view || view.state !== "validated") {
      return;
    }
    this.#views.set(proposalId, { ...view, working: true });
    if (this.#workingTimeoutMs === null) {
      return;
    }
    this.#clearWorkingTimer(proposalId);
    this.#workingTimers.set(
      proposalId,
      setTimeout(() => {
        this.#workingTimers.delete(proposalId);
        const stuck = this.#views.get(proposalId);
        // No state change arrived: hand the decision back to the user.
        if (stuck?.working) {
          this.#views.set(proposalId, { ...stuck, working: false });
          this.#publish();
        }
      }, this.#workingTimeoutMs),
    );
  }

  #clearWorkingTimer(proposalId: string): void {
    const timer = this.#workingTimers.get(proposalId);
    if (timer !== undefined) {
      clearTimeout(timer);
      this.#workingTimers.delete(proposalId);
    }
  }

  /** Store contract for `useSyncExternalStore`. */
  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /** Store contract for `useSyncExternalStore`. */
  getSnapshot = (): SessionSnapshot => this.#snapshot;

  /** Stops listening to the transport. */
  dispose(): void {
    this.#unsubscribe();
    this.#listeners.clear();
    for (const timer of this.#workingTimers.values()) {
      clearTimeout(timer);
    }
    this.#workingTimers.clear();
    for (const timer of this.#suggestionTimers.values()) {
      clearTimeout(timer);
    }
    this.#suggestionTimers.clear();
  }

  #send(event: ClientEvent): void {
    this.#transport.send(event);
  }

  #onServerEvent(event: ServerEvent): void {
    if (!KNOWN_SERVER_TYPES.has(event.type)) {
      return; // spec §13: a message type this client does not know is ignored
    }
    // Any server event means the agent has started responding to the chat,
    // except what a suggestion request produced: that is no chat reply.
    if (!this.#belongsToSuggestion(event)) {
      this.#awaitingReply = false;
    }
    switch (event.type) {
      case "chat_message": {
        if (event.done) {
          this.#openStreams.delete(event.msg_id);
        } else {
          this.#openStreams.add(event.msg_id);
        }
        // Streaming: `done: false` events carry fragments sharing a msg_id;
        // the closing `done: true` carries the authoritative full text and
        // replaces whatever accumulated (clients ignoring deltas stay
        // correct — the final message is complete on its own).
        const index = this.#transcript.findIndex((entry) => entry.id === event.msg_id);
        if (index === -1) {
          this.#transcript = [
            ...this.#transcript,
            { id: event.msg_id, role: "assistant", text: event.text },
          ];
        } else {
          const existing = this.#transcript[index] as ChatEntry;
          const text = event.done ? event.text : existing.text + event.text;
          const next = [...this.#transcript];
          next[index] = { ...existing, text };
          this.#transcript = next;
        }
        break;
      }
      case "action_proposal": {
        // The message is the proposal: its fields sit beside `type`.
        const proposal: ActionProposal = event;
        if (!this.#views.has(proposal.proposal_id)) {
          this.#order.push(proposal.proposal_id);
        }
        const requestId = proposal.request_id ?? null;
        // A chat proposal anchors to the user turn it answers; a suggestion
        // proposal belongs at its suggestion point, never to a turn.
        const turnId =
          requestId !== null
            ? null
            : ([...this.#transcript].reverse().find((entry) => entry.role === "user")?.id ??
              null);
        this.#views.set(proposal.proposal_id, {
          proposal,
          state: "validated",
          turnId,
          requestId,
          working: false,
        });
        const suggestion = requestId !== null ? this.#suggestions.get(requestId) : undefined;
        if (suggestion && !suggestion.proposalIds.includes(proposal.proposal_id)) {
          this.#setSuggestion({
            ...suggestion,
            proposalIds: [...suggestion.proposalIds, proposal.proposal_id],
          });
        }
        break;
      }
      case "proposal_state_changed": {
        this.#clearWorkingTimer(event.proposal_id);
        const view = this.#views.get(event.proposal_id);
        if (!view) {
          break;
        }
        // Unrecognized state: fail closed, terminal (spec §11).
        const state = KNOWN_STATES.has(event.state)
          ? (event.state as ProposalLifecycleState)
          : "unknown";
        const next: ProposalView = { ...view, state, working: false };
        if (event.reason != null) {
          next.reason = event.reason;
        }
        if (event.result !== undefined) {
          next.result = event.result;
        }
        this.#views.set(event.proposal_id, next);
        break;
      }
      case "error": {
        // A stream error aborts any in-flight assistant message.
        this.#openStreams.clear();
        this.#lastError = {
          code: event.code,
          message: event.message,
          recoverable: event.recoverable,
        };
        if (!event.recoverable) {
          // The session is over (spec §6.3): no result will come.
          this.#failPendingSuggestions();
        }
        break;
      }
      case "suggestion_result": {
        const view = this.#suggestions.get(event.request_id);
        if (!view) {
          break; // not a request of this session, or a replaced/dismissed one
        }
        this.#clearSuggestionTimer(event.request_id);
        // A status this client does not know is treated as `none` (spec §6.3).
        const status = KNOWN_SUGGESTION_STATUSES.has(event.status)
          ? (event.status as SuggestionStatus)
          : "none";
        const next: SuggestionView = {
          requestId: view.requestId,
          suggestionId: view.suggestionId,
          status,
          proposalIds: view.proposalIds,
        };
        // Absent and null both mean no value; a value only comes with `suggested`.
        if (status === "suggested" && event.value != null) {
          next.value = event.value;
        }
        if (event.note != null) {
          next.note = event.note;
        }
        this.#setSuggestion(next);
        break;
      }
    }
    this.#publish();
  }

  /** True for a server event a suggestion request produced. */
  #belongsToSuggestion(event: ServerEvent): boolean {
    switch (event.type) {
      case "suggestion_result":
        return true;
      case "action_proposal":
        return event.request_id != null;
      case "proposal_state_changed":
        return (this.#views.get(event.proposal_id)?.requestId ?? null) !== null;
      default:
        return false;
    }
  }

  #failPendingSuggestions(): void {
    for (const view of this.#suggestions.values()) {
      if (view.status === "pending") {
        this.#clearSuggestionTimer(view.requestId);
        this.#setSuggestion({ ...view, status: "failed" });
      }
    }
  }

  #publish(): void {
    const proposals = this.#order
      .map((id) => this.#views.get(id))
      .filter((view): view is ProposalView => view !== undefined);
    this.#snapshot = {
      transcript: this.#transcript,
      proposals,
      pending: proposals.filter((view) => view.state === "validated"),
      busy:
        this.#openStreams.size > 0 ? "streaming" : this.#awaitingReply ? "thinking" : "idle",
      lastError: this.#lastError,
      suggestions: this.#suggestionList,
      suggesting: this.#suggestionList.some((view) => view.status === "pending"),
    };
    for (const listener of this.#listeners) {
      listener();
    }
  }
}
