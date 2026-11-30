/**
 * Client conformance vectors (spec/vectors/client/*.json): drives
 * `AgentSession` over a fake transport per the steps in each vector,
 * asserting snapshot state and outbound wire shapes. The vectors are the
 * language-neutral contract; this suite is the TypeScript runner.
 */

import { readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

import type { AppContext, ServerEvent } from "../src/envelope";
import { AgentSession, type SessionSnapshot } from "../src/session";
import { FakeTransport } from "./fake-transport";
import { type Bindings, matchValue } from "./vector-matcher";

const VECTORS_DIR = path.join(__dirname, "../../../spec/vectors/client");

interface ClientAction {
  send_message?: string;
  update_context?: AppContext;
  confirm?: string;
  reject?: string;
  request_suggestion?: string;
}

interface ClientVectorStep {
  client?: ClientAction;
  server?: ServerEvent;
  assert?: Record<string, unknown>;
  assert_sent?: Record<string, unknown>;
  assert_sent_first?: Record<string, unknown>;
}

interface ClientVector {
  name: string;
  description?: string;
  spec?: string[];
  steps: ClientVectorStep[];
}

const CONTEXT: AppContext = { route: "/transactions/tx_581", selected_record_id: "tx_581" };

function loadVectors(): ClientVector[] {
  return readdirSync(VECTORS_DIR)
    .filter((file) => file.endsWith(".json"))
    .sort()
    .map((file) => {
      const vector = JSON.parse(readFileSync(path.join(VECTORS_DIR, file), "utf8")) as ClientVector;
      expect(vector.name, `vector name must match file stem: ${file}`).toBe(
        file.replace(/\.json$/, ""),
      );
      return vector;
    });
}

/**
 * Projects the snapshot into the vector-visible shape: `pending_count`
 * replaces the pending array, transcript/proposals/suggestions keep only
 * the fields vectors assert on. A proposal's `turn` is the index in
 * `transcript` of the user turn it is anchored to, or null.
 */
function project(snapshot: SessionSnapshot): Record<string, unknown> {
  const turnIndex = (turnId: string | null): number | null => {
    const index = snapshot.transcript.findIndex((entry) => entry.id === turnId);
    return index === -1 ? null : index;
  };
  return {
    busy: snapshot.busy,
    pending_count: snapshot.pending.length,
    transcript: snapshot.transcript.map(({ role, text }) => ({ role, text })),
    proposals: snapshot.proposals.map((view) => ({
      proposal_id: view.proposal.proposal_id,
      state: view.state,
      working: view.working,
      request_id: view.requestId,
      turn: turnIndex(view.turnId),
      ...(view.reason !== undefined ? { reason: view.reason } : {}),
      ...(view.result !== undefined ? { result: view.result } : {}),
    })),
    suggesting: snapshot.suggesting,
    suggestions: snapshot.suggestions.map((view) => ({
      request_id: view.requestId,
      suggestion_id: view.suggestionId,
      status: view.status,
      proposal_ids: view.proposalIds,
      ...(view.value !== undefined ? { value: view.value } : {}),
      ...(view.note !== undefined ? { note: view.note } : {}),
    })),
    last_error: snapshot.lastError
      ? {
          code: snapshot.lastError.code,
          message: snapshot.lastError.message,
          recoverable: snapshot.lastError.recoverable,
        }
      : null,
  };
}

/**
 * Replaces `{"$ref": "NAME"}` in a scripted server event with the bound
 * value, so a vector can echo an ID the client generated (a `request_id`).
 */
function substituteRefs(value: unknown, bindings: Bindings, at: string): unknown {
  if (Array.isArray(value)) {
    return value.map((item) => substituteRefs(item, bindings, at));
  }
  if (typeof value === "object" && value !== null) {
    const entries = Object.entries(value);
    const [first] = entries;
    if (entries.length === 1 && first !== undefined && first[0] === "$ref") {
      const name = String(first[1]);
      if (!bindings.has(name)) {
        throw new Error(`${at}: $ref ${name} is not bound`);
      }
      return bindings.get(name);
    }
    return Object.fromEntries(
      entries.map(([key, child]) => [key, substituteRefs(child, bindings, at)]),
    );
  }
  return value;
}

function runClientAction(session: AgentSession, action: ClientAction): void {
  if (action.send_message !== undefined) {
    session.sendMessage(action.send_message);
  } else if (action.update_context !== undefined) {
    session.updateContext(action.update_context);
  } else if (action.confirm !== undefined) {
    session.confirm(action.confirm);
  } else if (action.reject !== undefined) {
    session.reject(action.reject);
  } else if (action.request_suggestion !== undefined) {
    session.requestSuggestion(action.request_suggestion);
  } else {
    throw new Error(`unknown client action: ${JSON.stringify(action)}`);
  }
}

describe("client conformance vectors", () => {
  for (const vector of loadVectors()) {
    it(vector.name, () => {
      const transport = new FakeTransport();
      const session = new AgentSession(transport, {
        context: CONTEXT,
        workingTimeoutMs: null,
        suggestionTimeoutMs: null,
      });
      const bindings: Bindings = new Map();
      try {
        vector.steps.forEach((step, index) => {
          const at = `step ${index}`;
          if (step.client) {
            runClientAction(session, step.client);
          } else if (step.server) {
            transport.emit(substituteRefs(step.server, bindings, at) as ServerEvent);
          } else if (step.assert) {
            matchValue(step.assert, project(session.getSnapshot()), bindings, at);
          } else if (step.assert_sent) {
            matchValue(step.assert_sent, transport.sent.at(-1), bindings, at);
          } else if (step.assert_sent_first) {
            matchValue(step.assert_sent_first, transport.sent[0], bindings, at);
          } else {
            throw new Error(`${at}: empty step`);
          }
        });
      } finally {
        session.dispose();
      }
    });
  }
});
