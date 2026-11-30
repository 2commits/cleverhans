import { afterEach, describe, expect, it, vi } from "vitest";

import { SPEC_VERSION, type SuggestionResult } from "../src/envelope";
import { AgentSession } from "../src/session";
import { FakeTransport, proposalEvent } from "./fake-transport";

function openSession() {
  const transport = new FakeTransport();
  const session = new AgentSession(transport, {
    context: { route: "/transactions/tx_581", selected_record_id: "tx_581" },
  });
  return { transport, session };
}

describe("AgentSession", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("sends init first, with the spec version", () => {
    const { transport } = openSession();

    expect(transport.sent[0]).toMatchObject({ type: "init", spec_version: SPEC_VERSION });
  });

  it("sendMessage appends a user transcript entry and sends user_message", () => {
    const { transport, session } = openSession();

    session.sendMessage("remove the co-buyer");

    expect(session.getSnapshot().transcript).toEqual([
      { id: "c-1", role: "user", text: "remove the co-buyer" },
    ]);
    expect(transport.sent[1]).toMatchObject({ type: "user_message", client_msg_id: "c-1" });
  });

  it("updateContext manages a monotonic context_seq", () => {
    const { transport, session } = openSession();

    session.updateContext({ route: "/a" });
    session.updateContext({ route: "/b" });

    expect(transport.sent.slice(1)).toMatchObject([
      { type: "context_update", context_seq: 1 },
      { type: "context_update", context_seq: 2 },
    ]);
  });

  it("an action_proposal arrives as pending", () => {
    const { transport, session } = openSession();

    transport.emit(proposalEvent("prop-1"));

    const snapshot = session.getSnapshot();
    expect(snapshot.pending).toHaveLength(1);
    expect(snapshot.pending[0]?.state).toBe("validated");
  });

  it("executed state carries the result and leaves pending", () => {
    const { transport, session } = openSession();
    transport.emit(proposalEvent("prop-1"));

    transport.emit({
      type: "proposal_state_changed",
      proposal_id: "prop-1",
      state: "executed",
      result: { removed: true },
    });

    const snapshot = session.getSnapshot();
    expect(snapshot.pending).toHaveLength(0);
    expect(snapshot.proposals[0]).toMatchObject({
      state: "executed",
      result: { removed: true },
    });
  });

  it("an unrecognized wire state fails closed as terminal unknown", () => {
    const { transport, session } = openSession();
    transport.emit(proposalEvent("prop-1"));

    transport.emit({
      type: "proposal_state_changed",
      proposal_id: "prop-1",
      state: "half_executed_v2",
    });

    const snapshot = session.getSnapshot();
    expect(snapshot.proposals[0]?.state).toBe("unknown");
    expect(snapshot.pending).toHaveLength(0);
  });

  it("chat deltas accumulate and the final message is authoritative", () => {
    const { transport, session } = openSession();

    transport.emit({ type: "chat_message", msg_id: "msg-1", text: "Hel", done: false });
    transport.emit({ type: "chat_message", msg_id: "msg-1", text: "lo.", done: false });
    transport.emit({ type: "chat_message", msg_id: "msg-1", text: "Hello.", done: true });

    expect(session.getSnapshot().transcript).toEqual([
      { id: "msg-1", role: "assistant", text: "Hello." },
    ]);
  });

  it("confirm and reject send the matching client events", () => {
    const { transport, session } = openSession();

    session.confirm("prop-1");
    session.reject("prop-2", "changed my mind");

    expect(transport.sent.slice(1)).toEqual([
      { type: "confirm_action", proposal_id: "prop-1" },
      { type: "reject_action", proposal_id: "prop-2", reason: "changed my mind" },
    ]);
  });

  it("confirm marks the proposal working until the state change lands", () => {
    const { transport, session } = openSession();
    transport.emit(proposalEvent("prop-1"));

    session.confirm("prop-1");
    expect(session.getSnapshot().proposals[0]).toMatchObject({
      state: "validated",
      working: true,
    });

    transport.emit({ type: "proposal_state_changed", proposal_id: "prop-1", state: "executed" });
    expect(session.getSnapshot().proposals[0]).toMatchObject({
      state: "executed",
      working: false,
    });
  });

  it("a working proposal reverts to actionable when the server never answers", () => {
    vi.useFakeTimers();
    const { transport, session } = openSession();
    transport.emit(proposalEvent("prop-1"));
    session.confirm("prop-1");
    expect(session.getSnapshot().proposals[0]?.working).toBe(true);

    vi.advanceTimersByTime(10_000);

    expect(session.getSnapshot().proposals[0]).toMatchObject({
      state: "validated",
      working: false,
    });
  });

  it("a server answer within the window cancels the working timeout", () => {
    vi.useFakeTimers();
    const { transport, session } = openSession();
    transport.emit(proposalEvent("prop-1"));
    session.confirm("prop-1");
    transport.emit({ type: "proposal_state_changed", proposal_id: "prop-1", state: "executed" });

    vi.advanceTimersByTime(60_000);

    expect(session.getSnapshot().proposals[0]).toMatchObject({
      state: "executed",
      working: false,
    });
  });

  it("proposals anchor to the user turn they answered", () => {
    const { transport, session } = openSession();
    transport.emit(proposalEvent("prop-0"));
    session.sendMessage("first");
    transport.emit(proposalEvent("prop-1"));
    session.sendMessage("second");
    transport.emit(proposalEvent("prop-2"));

    const [before, first, second] = session.getSnapshot().proposals;
    expect(before?.turnId).toBeNull();
    expect(first?.turnId).toBe("c-1");
    expect(second?.turnId).toBe("c-2");
  });

  it("busy walks thinking → streaming → idle across a turn", () => {
    const { transport, session } = openSession();
    expect(session.getSnapshot().busy).toBe("idle");

    session.sendMessage("rename this");
    expect(session.getSnapshot().busy).toBe("thinking");

    transport.emit({ type: "chat_message", msg_id: "m-1", text: "Sure", done: false });
    expect(session.getSnapshot().busy).toBe("streaming");

    transport.emit({ type: "chat_message", msg_id: "m-1", text: "Sure thing.", done: true });
    expect(session.getSnapshot().busy).toBe("idle");
  });

  it("a proposal arriving without chat text also clears thinking", () => {
    const { transport, session } = openSession();
    session.sendMessage("rename this");

    transport.emit(proposalEvent("prop-1"));

    expect(session.getSnapshot().busy).toBe("idle");
  });

  it("a stream error aborts any in-flight assistant message", () => {
    const { transport, session } = openSession();
    session.sendMessage("rename this");
    transport.emit({ type: "chat_message", msg_id: "m-1", text: "Sur", done: false });

    transport.emit({ type: "error", code: "llm_error", message: "down", recoverable: true });

    expect(session.getSnapshot().busy).toBe("idle");
  });

  it("stream errors land in lastError", () => {
    const { transport, session } = openSession();

    transport.emit({
      type: "error",
      code: "llm_error",
      message: "provider down",
      recoverable: true,
    });

    expect(session.getSnapshot().lastError).toEqual({
      code: "llm_error",
      message: "provider down",
      recoverable: true,
    });
  });
});

function suggestionResult(
  requestId: string,
  fields: Partial<SuggestionResult> = {},
): SuggestionResult {
  return {
    type: "suggestion_result",
    request_id: requestId,
    suggestion_id: "note.title.suggest",
    status: "suggested",
    proposal_ids: [],
    ...fields,
  };
}

describe("AgentSession context", () => {
  it("init and updateContext carry context.views unchanged", () => {
    const transport = new FakeTransport();
    const session = new AgentSession(transport, {
      context: { route: "/notes/n_1", views: ["note.detail", "note.recent"] },
    });

    session.updateContext({ route: "/notes/n_2", views: ["note.detail"] });

    expect(transport.sent[0]).toMatchObject({
      type: "init",
      context: { views: ["note.detail", "note.recent"] },
    });
    expect(transport.sent[1]).toMatchObject({
      type: "context_update",
      context: { views: ["note.detail"] },
    });
  });
});

describe("AgentSession suggestions", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("requestSuggestion sends request_suggestion and records a pending view", () => {
    const { transport, session } = openSession();

    const requestId = session.requestSuggestion("note.title.suggest");

    expect(transport.sent.at(-1)).toEqual({
      type: "request_suggestion",
      suggestion_id: "note.title.suggest",
      request_id: requestId,
    });
    const snapshot = session.getSnapshot();
    expect(snapshot.suggestions).toEqual([
      { requestId, suggestionId: "note.title.suggest", status: "pending", proposalIds: [] },
    ]);
    expect(snapshot.suggesting).toBe(true);
  });

  it("request ids are unique within the session", () => {
    const { session } = openSession();

    const first = session.requestSuggestion("note.title.suggest");
    const second = session.requestSuggestion("note.tags.suggest");

    expect(first).not.toBe(second);
  });

  it("a suggested value folds into the view and ends the pending signal", () => {
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.title.suggest");

    transport.emit(suggestionResult(requestId, { value: "Weekly review" }));

    const snapshot = session.getSnapshot();
    expect(snapshot.suggestions[0]).toMatchObject({ status: "suggested", value: "Weekly review" });
    expect(snapshot.suggesting).toBe(false);
  });

  it("an unknown status is folded as none, without a value", () => {
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.title.suggest");

    transport.emit(suggestionResult(requestId, { status: "deferred", value: "ignored" }));

    const view = session.getSnapshot().suggestions[0];
    expect(view?.status).toBe("none");
    expect(view).not.toHaveProperty("value");
  });

  it("a failed result keeps its note", () => {
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.missing");

    transport.emit(
      suggestionResult(requestId, { status: "failed", note: "not a suggestion point" }),
    );

    expect(session.getSnapshot().suggestions[0]).toMatchObject({
      status: "failed",
      note: "not a suggestion point",
    });
  });

  it("a result for a request this session did not send is ignored", () => {
    const { transport, session } = openSession();
    session.requestSuggestion("note.title.suggest");
    const before = session.getSnapshot();

    transport.emit(suggestionResult("rq-unknown"));

    expect(session.getSnapshot().suggestions).toBe(before.suggestions);
    expect(session.getSnapshot().suggestions[0]?.status).toBe("pending");
  });

  it("a proposal with request_id attaches to the suggestion, not to a chat turn", () => {
    const { transport, session } = openSession();
    session.sendMessage("hello");
    const requestId = session.requestSuggestion("note.actions.suggest");

    transport.emit({ ...proposalEvent("prop-1"), request_id: requestId });

    const snapshot = session.getSnapshot();
    expect(snapshot.proposals[0]).toMatchObject({ turnId: null, requestId, state: "validated" });
    expect(snapshot.suggestions[0]).toMatchObject({ status: "pending", proposalIds: ["prop-1"] });

    transport.emit(suggestionResult(requestId, { proposal_ids: ["prop-1"] }));
    expect(session.getSnapshot().proposals).toHaveLength(1);
    expect(session.getSnapshot().suggestions[0]).toMatchObject({
      status: "suggested",
      proposalIds: ["prop-1"],
    });
  });

  it("a suggestion proposal is confirmed and folded like any other", () => {
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.actions.suggest");
    transport.emit({ ...proposalEvent("prop-1"), request_id: requestId });

    session.confirm("prop-1");
    expect(transport.sent.at(-1)).toEqual({ type: "confirm_action", proposal_id: "prop-1" });
    transport.emit({ type: "proposal_state_changed", proposal_id: "prop-1", state: "executed" });

    expect(session.getSnapshot().proposals[0]).toMatchObject({
      state: "executed",
      requestId,
      working: false,
    });
  });

  it("a suggestion request and what it produces do not change busy", () => {
    const { transport, session } = openSession();
    const idle = session.requestSuggestion("note.title.suggest");
    expect(session.getSnapshot().busy).toBe("idle");
    transport.emit(suggestionResult(idle));
    expect(session.getSnapshot().busy).toBe("idle");

    session.sendMessage("hello");
    const requestId = session.requestSuggestion("note.actions.suggest");
    transport.emit({ ...proposalEvent("prop-1"), request_id: requestId });
    transport.emit(suggestionResult(requestId, { proposal_ids: ["prop-1"] }));

    expect(session.getSnapshot().busy).toBe("thinking");
  });

  it("a new request for the same point replaces the earlier view", () => {
    const { transport, session } = openSession();
    const first = session.requestSuggestion("note.title.suggest");
    const second = session.requestSuggestion("note.title.suggest");

    transport.emit(suggestionResult(first, { value: "late" }));

    expect(session.getSnapshot().suggestions).toEqual([
      {
        requestId: second,
        suggestionId: "note.title.suggest",
        status: "pending",
        proposalIds: [],
      },
    ]);
  });

  it("dismissSuggestion forgets the view; a late result is ignored", () => {
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.title.suggest");

    session.dismissSuggestion(requestId);
    transport.emit(suggestionResult(requestId, { value: "late" }));

    expect(session.getSnapshot().suggestions).toEqual([]);
    expect(session.getSnapshot().suggesting).toBe(false);
  });

  it("a pending suggestion fails when no result arrives in time", () => {
    vi.useFakeTimers();
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.title.suggest");

    vi.advanceTimersByTime(60_000);
    expect(session.getSnapshot().suggestions[0]?.status).toBe("failed");

    // The agent's answer still wins when it arrives late.
    transport.emit(suggestionResult(requestId, { value: "Weekly review" }));
    expect(session.getSnapshot().suggestions[0]).toMatchObject({
      status: "suggested",
      value: "Weekly review",
    });
  });

  it("a result within the window cancels the suggestion timeout", () => {
    vi.useFakeTimers();
    const { transport, session } = openSession();
    const requestId = session.requestSuggestion("note.title.suggest");
    transport.emit(suggestionResult(requestId, { status: "none" }));

    vi.advanceTimersByTime(120_000);

    expect(session.getSnapshot().suggestions[0]?.status).toBe("none");
  });

  it("a non-recoverable error fails every pending suggestion", () => {
    const { transport, session } = openSession();
    session.requestSuggestion("note.title.suggest");

    transport.emit({ type: "error", code: "init_required", message: "x", recoverable: false });

    expect(session.getSnapshot().suggestions[0]?.status).toBe("failed");
    expect(session.getSnapshot().suggesting).toBe(false);
  });

  it("a recoverable error leaves pending suggestions pending", () => {
    const { transport, session } = openSession();
    session.requestSuggestion("note.title.suggest");

    transport.emit({ type: "error", code: "llm_error", message: "x", recoverable: true });

    expect(session.getSnapshot().suggestions[0]?.status).toBe("pending");
  });

  it("the suggestions list keeps its reference when only the chat changed", () => {
    const { transport, session } = openSession();
    session.requestSuggestion("note.title.suggest");
    const before = session.getSnapshot().suggestions;

    transport.emit({ type: "chat_message", msg_id: "m-1", text: "Hi", done: true });

    expect(session.getSnapshot().suggestions).toBe(before);
  });
});
