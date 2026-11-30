import { act, fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { ServerEvent } from "../src/envelope";

import { AgentProvider, useSuggestion } from "../src/context";
import { Proposal } from "../src/primitives";
import { BlockRouter, PendingProposals, type BlockProps } from "../src/router";
import { AgentSession } from "../src/session";
import { FakeTransport, proposalEvent } from "./fake-transport";

function ConfirmBlock(props: BlockProps) {
  return (
    <Proposal.Root {...props}>
      <Proposal.Title />
      <Proposal.Confirm />
    </Proposal.Root>
  );
}

/** A comment field with a suggest button: the app puts the value in its own field. */
function TitleField(props: { onValue: (value: unknown) => void }) {
  const suggestion = useSuggestion("note.title.suggest");
  return (
    <div>
      <button type="button" disabled={suggestion.pending} onClick={() => suggestion.request()}>
        Suggest
      </button>
      <span data-testid="status">{suggestion.status}</span>
      {suggestion.status === "suggested" && (
        <button type="button" onClick={() => props.onValue(suggestion.value)}>
          Use
        </button>
      )}
      {suggestion.note !== undefined && <p>{suggestion.note}</p>}
      <button type="button" onClick={suggestion.dismiss}>
        Dismiss
      </button>
    </div>
  );
}

function ActionPoint() {
  const suggestion = useSuggestion("note.actions.suggest");
  return (
    <div data-testid="point">
      <button type="button" onClick={() => suggestion.request()}>
        Review
      </button>
      {suggestion.proposals.map((view) => (
        <BlockRouter
          key={view.proposal.proposal_id}
          proposalId={view.proposal.proposal_id}
          components={{ confirm: ConfirmBlock }}
        />
      ))}
    </div>
  );
}

function openSession() {
  const transport = new FakeTransport();
  const session = new AgentSession(transport, { context: { route: "/" } });
  const emit = (event: ServerEvent) => {
    act(() => transport.emit(event));
  };
  return { transport, session, emit };
}

describe("useSuggestion", () => {
  it("is idle before a request, pending after it, then hands over the value", () => {
    const { transport, session, emit } = openSession();
    const taken: unknown[] = [];
    render(
      <AgentProvider session={session}>
        <TitleField onValue={(value) => taken.push(value)} />
      </AgentProvider>,
    );
    expect(screen.getByTestId("status").textContent).toBe("idle");

    fireEvent.click(screen.getByText("Suggest"));
    const sent = transport.sent.at(-1);
    expect(sent).toMatchObject({ type: "request_suggestion", suggestion_id: "note.title.suggest" });
    expect(screen.getByTestId("status").textContent).toBe("pending");
    expect((screen.getByText("Suggest") as HTMLButtonElement).disabled).toBe(true);

    const requestId = sent?.type === "request_suggestion" ? sent.request_id : "";
    emit({
      type: "suggestion_result",
      request_id: requestId,
      suggestion_id: "note.title.suggest",
      status: "suggested",
      value: "Weekly review",
      proposal_ids: [],
    });
    expect(screen.getByTestId("status").textContent).toBe("suggested");
    // Nothing is applied until the app acts on the value.
    expect(taken).toEqual([]);

    fireEvent.click(screen.getByText("Use"));
    expect(taken).toEqual(["Weekly review"]);
  });

  it("dismiss returns the point to idle", () => {
    const { session } = openSession();
    render(
      <AgentProvider session={session}>
        <TitleField onValue={() => {}} />
      </AgentProvider>,
    );
    fireEvent.click(screen.getByText("Suggest"));

    fireEvent.click(screen.getByText("Dismiss"));

    expect(screen.getByTestId("status").textContent).toBe("idle");
    expect(session.getSnapshot().suggestions).toEqual([]);
  });

  it("renders an action suggestion's proposals at the point, not among pending chat proposals", () => {
    const { transport, session, emit } = openSession();
    render(
      <AgentProvider session={session}>
        <div data-testid="chat">
          <PendingProposals components={{ confirm: ConfirmBlock }} />
        </div>
        <ActionPoint />
      </AgentProvider>,
    );
    fireEvent.click(screen.getByText("Review"));
    const sent = transport.sent.at(-1);
    const requestId = sent?.type === "request_suggestion" ? sent.request_id : "";

    emit({ ...proposalEvent("prop-1"), request_id: requestId });

    expect(screen.getByTestId("point").textContent).toContain("Remove co-buyer");
    expect(screen.getByTestId("chat").textContent).toBe("");

    fireEvent.click(screen.getByText("Confirm"));
    expect(transport.sent.at(-1)).toEqual({ type: "confirm_action", proposal_id: "prop-1" });
  });
});
