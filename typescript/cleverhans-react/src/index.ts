export {
  SPEC_VERSION,
  type ActionProposal,
  type AgentTransport,
  type AppContext,
  type ChatMessage,
  type ClientEvent,
  type ConfirmAction,
  type ContextUpdate,
  type DryRunPreview,
  type ErrorMessage,
  type Init,
  type ProposalLifecycleState,
  type ProposalStateChanged,
  type RejectAction,
  type RequestSuggestion,
  type ServerEvent,
  type SuggestionResult,
  type UserMessage,
} from "./envelope";
export {
  AgentSession,
  type AgentSessionOptions,
  type ChatEntry,
  type ProposalView,
  type SessionBusyState,
  type SessionError,
  type SessionSnapshot,
  type SuggestionStatus,
  type SuggestionView,
} from "./session";
export {
  AgentProvider,
  useAgentSession,
  useAgentProposal,
  useSuggestion,
  type AgentProposalHandle,
  type AgentSessionHandle,
  type SuggestionHandle,
} from "./context";
export {
  BlockRouter,
  PendingProposals,
  type BlockComponents,
  type BlockProps,
} from "./router";
export { Proposal, useBlock } from "./primitives";
export {
  SUBPROTOCOL,
  createWebSocketTransport,
  type ClosableTransport,
  type WebSocketTransportOptions,
} from "./websocket";
export {
  HTTP_SESSION_ENDED,
  HTTP_TRANSPORT_ERROR,
  createHttpTransport,
  type FetchLike,
  type HttpTransportOptions,
} from "./http";
