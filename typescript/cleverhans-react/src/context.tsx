/**
 * Layer 1 (spec §10): React bindings over {@link AgentSession}. Pure
 * stream/lifecycle logic — no markup, no styling.
 */

import { createContext, useCallback, useContext, useMemo, useSyncExternalStore } from "react";
import type { ReactNode } from "react";

import type { AppContext } from "./envelope";
import type {
  AgentSession,
  ProposalView,
  SessionSnapshot,
  SuggestionStatus,
  SuggestionView,
} from "./session";

const SessionContext = createContext<AgentSession | null>(null);

/** Mounts a session for the tree below. The app owns the session lifetime. */
export function AgentProvider(props: {
  session: AgentSession;
  children?: ReactNode;
}): ReactNode {
  return (
    <SessionContext.Provider value={props.session}>{props.children}</SessionContext.Provider>
  );
}

function useSession(): AgentSession {
  const session = useContext(SessionContext);
  if (session === null) {
    throw new Error("cleverhans: no <AgentProvider> above this component");
  }
  return session;
}

/** Everything `useAgentSession` returns. */
export interface AgentSessionHandle {
  snapshot: SessionSnapshot;
  sendMessage: (text: string) => void;
  updateContext: (context: AppContext) => void;
  confirm: (proposalId: string) => void;
  reject: (proposalId: string, reason?: string) => void;
  /** Asks for a suggestion at a suggestion point; returns the `request_id`. */
  requestSuggestion: (suggestionId: string) => string;
  /** Forgets the view of a suggestion request. */
  dismissSuggestion: (requestId: string) => void;
}

/** Live session state plus the client-event actions. */
export function useAgentSession(): AgentSessionHandle {
  const session = useSession();
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot);
  return useMemo(
    () => ({
      snapshot,
      sendMessage: (text) => session.sendMessage(text),
      updateContext: (context) => session.updateContext(context),
      confirm: (proposalId) => session.confirm(proposalId),
      reject: (proposalId, reason) => session.reject(proposalId, reason),
      requestSuggestion: (suggestionId) => session.requestSuggestion(suggestionId),
      dismissSuggestion: (requestId) => session.dismissSuggestion(requestId),
    }),
    [session, snapshot],
  );
}

/** One proposal's view plus its confirm/reject actions. */
export interface AgentProposalHandle {
  view: ProposalView | undefined;
  confirm: () => void;
  reject: (reason?: string) => void;
}

/**
 * The spec §10 hook: lifecycle of a single proposal. Confirm/reject are the
 * only writes a frontend can perform on a proposal — naming is not firing.
 */
export function useAgentProposal(proposalId: string): AgentProposalHandle {
  const session = useSession();
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot);
  const view = snapshot.proposals.find((p) => p.proposal.proposal_id === proposalId);
  const confirm = useCallback(() => session.confirm(proposalId), [session, proposalId]);
  const reject = useCallback(
    (reason?: string) => session.reject(proposalId, reason),
    [session, proposalId],
  );
  return useMemo(() => ({ view, confirm, reject }), [view, confirm, reject]);
}

/** One suggestion point's latest request plus its actions. */
export interface SuggestionHandle {
  /** The view of the latest request for this point; `undefined` before a request or after `dismiss`. */
  view: SuggestionView | undefined;
  /** `"idle"` when there is no view, otherwise the view's status. */
  status: SuggestionStatus | "idle";
  /** True while the latest request waits for its result. */
  pending: boolean;
  /**
   * The suggested value at a value point. Hand it to the user (put it in
   * the field as a draft); library code never applies it (spec §12,
   * invariant 18).
   */
  value: unknown;
  /** The result's note, if any. */
  note: string | undefined;
  /** The proposals the latest request produced, in arrival order. */
  proposals: readonly ProposalView[];
  /** Sends a new request for this point; it replaces the current view. Returns the `request_id`. */
  request: () => string;
  /** Forgets the current view; does nothing without one. */
  dismiss: () => void;
}

/**
 * The common case of one suggestion point in a component (spec §4.5): the
 * latest request for `suggestionId`, its proposals, and request/dismiss.
 * The session keeps one view per point, so this is always the newest one.
 */
export function useSuggestion(suggestionId: string): SuggestionHandle {
  const session = useSession();
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot);
  const view = snapshot.suggestions.find((s) => s.suggestionId === suggestionId);
  const allProposals = snapshot.proposals;
  const proposals = useMemo(() => {
    if (!view || view.proposalIds.length === 0) {
      return NO_PROPOSALS;
    }
    return view.proposalIds
      .map((id) => allProposals.find((p) => p.proposal.proposal_id === id))
      .filter((p): p is ProposalView => p !== undefined);
  }, [view, allProposals]);
  const request = useCallback(
    () => session.requestSuggestion(suggestionId),
    [session, suggestionId],
  );
  const requestId = view?.requestId;
  const dismiss = useCallback(() => {
    if (requestId !== undefined) {
      session.dismissSuggestion(requestId);
    }
  }, [session, requestId]);
  return useMemo(
    () => ({
      view,
      status: view?.status ?? "idle",
      pending: view?.status === "pending",
      value: view?.value,
      note: view?.note,
      proposals,
      request,
      dismiss,
    }),
    [view, proposals, request, dismiss],
  );
}

const NO_PROPOSALS: readonly ProposalView[] = [];
