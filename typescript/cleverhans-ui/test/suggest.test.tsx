import {
  AgentProvider,
  AgentSession,
  type AgentTransport,
  type ClientEvent,
  type ServerEvent,
} from "@cleverhans/react";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { AgentChat, SuggestActions, SuggestValue } from "../src";

class FakeTransport implements AgentTransport {
  sent: ClientEvent[] = [];
  #handlers = new Set<(event: ServerEvent) => void>();

  send(event: ClientEvent): void {
    this.sent.push(event);
  }

  subscribe(onEvent: (event: ServerEvent) => void): () => void {
    this.#handlers.add(onEvent);
    return () => this.#handlers.delete(onEvent);
  }

  emit(event: ServerEvent): void {
    act(() => {
      for (const handler of this.#handlers) {
        handler(event);
      }
    });
  }

  /** The `request_id` of the last `request_suggestion` sent. */
  lastRequestId(): string {
    const sent = [...this.sent].reverse().find((event) => event.type === "request_suggestion");
    if (sent?.type !== "request_suggestion") {
      throw new Error("no request_suggestion sent");
    }
    return sent.request_id;
  }
}

/** The app's own field: the suggestion lands here only through `onValue`. */
function TitleForm() {
  const [title, setTitle] = useState("");
  return (
    <div>
      <input aria-label="Title" value={title} onChange={(e) => setTitle(e.target.value)} />
      <SuggestValue
        suggestionId="note.title.suggest"
        onValue={(value) => {
          if (typeof value === "string") {
            setTitle(value);
          }
        }}
      />
    </div>
  );
}

function mount(ui: ReactNode) {
  const transport = new FakeTransport();
  const session = new AgentSession(transport, { context: { route: "/notes/n_7" } });
  render(<AgentProvider session={session}>{ui}</AgentProvider>);
  return { transport, session };
}

function titleField(): HTMLInputElement {
  return screen.getByLabelText("Title") as HTMLInputElement;
}

describe("SuggestValue", () => {
  it("sends request_suggestion and shows the pending state", () => {
    const { transport } = mount(<TitleForm />);

    fireEvent.click(screen.getByText("Suggest"));

    expect(transport.sent.at(-1)).toMatchObject({
      type: "request_suggestion",
      suggestion_id: "note.title.suggest",
    });
    expect(screen.getByText("Suggesting")).toBeDefined();
    const button = screen.getByText("Suggesting").closest("button");
    expect(button?.disabled).toBe(true);
  });

  it("hands the value to the app, which puts it in its own field", () => {
    const { transport, session } = mount(<TitleForm />);
    fireEvent.click(screen.getByText("Suggest"));

    transport.emit({
      type: "suggestion_result",
      request_id: transport.lastRequestId(),
      suggestion_id: "note.title.suggest",
      status: "suggested",
      value: "Weekly review",
      proposal_ids: [],
    });

    expect(titleField().value).toBe("Weekly review");
    // Handed over once: the request is dismissed and the button is ready again.
    expect(session.getSnapshot().suggestions).toEqual([]);
    expect(screen.getByText("Suggest")).toBeDefined();
  });

  it("the user's edits stay after the hand-off", () => {
    const { transport } = mount(<TitleForm />);
    fireEvent.click(screen.getByText("Suggest"));
    transport.emit({
      type: "suggestion_result",
      request_id: transport.lastRequestId(),
      suggestion_id: "note.title.suggest",
      status: "suggested",
      value: "Weekly review",
      proposal_ids: [],
    });

    fireEvent.change(titleField(), { target: { value: "Weekly review, part 2" } });
    transport.emit({ type: "chat_message", msg_id: "m-1", text: "Hi", done: true });

    expect(titleField().value).toBe("Weekly review, part 2");
  });

  it("shows the note when nothing was suggested and leaves the field alone", () => {
    const { transport } = mount(<TitleForm />);
    fireEvent.click(screen.getByText("Suggest"));

    transport.emit({
      type: "suggestion_result",
      request_id: transport.lastRequestId(),
      suggestion_id: "note.title.suggest",
      status: "failed",
      proposal_ids: [],
      note: "model unavailable",
    });

    expect(screen.getByText("model unavailable")).toBeDefined();
    expect(titleField().value).toBe("");
  });
});

describe("SuggestActions", () => {
  it("renders the request's proposals at the point; the chat shows none of them", () => {
    const transport = new FakeTransport();
    const session = new AgentSession(transport, { context: { route: "/notes/n_7" } });
    render(
      <AgentProvider session={session}>
        <div data-testid="point">
          <SuggestActions suggestionId="note.review.suggest" label="Review" />
        </div>
        <AgentChat />
      </AgentProvider>,
    );
    fireEvent.click(screen.getByText("Review"));

    transport.emit({
      type: "action_proposal",
      proposal_id: "prop-1",
      action_id: "note.archive",
      params: {},
      block_type: "confirm",
      slots: { title: "Archive note" },
      context_seq: 0,
      request_id: transport.lastRequestId(),
    });

    expect(screen.getByTestId("point").textContent).toContain("Archive note");
    expect(screen.getAllByText("Archive note")).toHaveLength(1);
    // The chat stays empty: no orphan card, no actions filter.
    expect(screen.getByText(/I’ll propose, you decide/)).toBeDefined();
    expect(screen.queryByText("Actions (1)")).toBeNull();

    fireEvent.click(screen.getByText("Confirm"));
    expect(transport.sent.at(-1)).toEqual({ type: "confirm_action", proposal_id: "prop-1" });
  });

  it("shows a fallback line when the point had nothing to suggest", () => {
    const { transport } = mount(<SuggestActions suggestionId="note.review.suggest" />);
    fireEvent.click(screen.getByText("Suggest"));

    transport.emit({
      type: "suggestion_result",
      request_id: transport.lastRequestId(),
      suggestion_id: "note.review.suggest",
      status: "none",
      proposal_ids: [],
    });

    expect(screen.getByText("No suggestion")).toBeDefined();
  });
});
