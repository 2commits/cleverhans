/**
 * Suggestion points (spec §4.5), styled: a "suggest" button for a place in
 * the app, outside the chat. Two kinds, as in the spec:
 *
 * - `<SuggestValue>` asks a value point and hands the value to the app
 *   through `onValue`. It never writes the value anywhere itself: the app
 *   puts it in its own field as a draft, and the user saves through the
 *   app's normal path (spec §12, invariant 18).
 * - `<SuggestActions>` asks an action point and renders the proposals it
 *   produced with the block router, at the point instead of in the chat.
 *
 * ```tsx
 * const [title, setTitle] = useState("");
 * <input value={title} onChange={(e) => setTitle(e.target.value)} />
 * <SuggestValue
 *   suggestionId="note.title.suggest"
 *   onValue={(value) => typeof value === "string" && setTitle(value)}
 * />
 * ```
 */

import {
  BlockRouter,
  useSuggestion,
  type BlockComponents,
  type SuggestionHandle,
} from "@cleverhans/react";
import { useEffect, useRef } from "react";
import type { ReactNode } from "react";

import { DEFAULT_BLOCKS } from "./blocks";

/** The button: idle label, or the pulse while the request is pending. */
function SuggestButton(props: { suggestion: SuggestionHandle; label: ReactNode }): ReactNode {
  const { suggestion } = props;
  return (
    <button
      type="button"
      className="ch-btn ch-suggest-btn"
      data-cleverhans-suggest-button
      disabled={suggestion.pending}
      aria-busy={suggestion.pending}
      onClick={() => {
        suggestion.request();
      }}
    >
      {suggestion.pending ? (
        <>
          <span>Suggesting</span>
          <span className="ch-dots" aria-hidden="true">
            <span />
            <span />
            <span />
          </span>
        </>
      ) : (
        props.label
      )}
    </button>
  );
}

/** The line under the button when the request produced nothing. */
function SuggestNote(props: { suggestion: SuggestionHandle }): ReactNode {
  const { status, note } = props.suggestion;
  if (status !== "none" && status !== "failed") {
    return null;
  }
  const fallback = status === "none" ? "No suggestion" : "Suggestion unavailable";
  return (
    <p className="ch-suggest-note" data-cleverhans-suggest-note role="status">
      {note ?? fallback}
    </p>
  );
}

/** Props for {@link SuggestValue}. */
export interface SuggestValueProps {
  /** The registered value point to ask. */
  suggestionId: string;
  /**
   * Receives the suggested value, once per request. Put it in your own
   * field as a draft; the user takes, edits or discards it. The value is
   * any JSON value of the point's type, so check its type before use.
   */
  onValue: (value: unknown) => void;
  /** Button content. Default: "Suggest". */
  label?: ReactNode;
  className?: string;
}

/**
 * A button that asks a value point for a suggestion and hands the value to
 * `onValue`. After the hand-off the request is dismissed: the value is the
 * app's, and a remount cannot hand it over again and overwrite the user's
 * edits.
 */
export function SuggestValue(props: SuggestValueProps): ReactNode {
  const suggestion = useSuggestion(props.suggestionId);
  const onValue = useRef(props.onValue);
  useEffect(() => {
    onValue.current = props.onValue;
  });
  const { view, dismiss } = suggestion;

  useEffect(() => {
    if (view?.status === "suggested" && view.value !== undefined) {
      const value = view.value;
      dismiss();
      onValue.current(value);
    }
  }, [view, dismiss]);

  return (
    <div
      className={props.className ?? "ch-suggest"}
      data-cleverhans-suggest={props.suggestionId}
      data-status={suggestion.status}
    >
      <SuggestButton suggestion={suggestion} label={props.label ?? "Suggest"} />
      <SuggestNote suggestion={suggestion} />
    </div>
  );
}

/** Props for {@link SuggestActions}. */
export interface SuggestActionsProps {
  /** The registered action point to ask. */
  suggestionId: string;
  /**
   * Block components, merged over the styled defaults (`confirm`,
   * `bulk_preview`), as in `AgentChat`.
   */
  components?: BlockComponents;
  /** Button content. Default: "Suggest". */
  label?: ReactNode;
  className?: string;
}

/**
 * A button that asks an action point, and the proposals of its latest
 * request rendered through the block router. Each proposal goes through the
 * normal lifecycle: the user confirms or rejects it here.
 */
export function SuggestActions(props: SuggestActionsProps): ReactNode {
  const suggestion = useSuggestion(props.suggestionId);
  const components = { ...DEFAULT_BLOCKS, ...props.components };
  return (
    <div
      className={props.className ?? "ch-suggest"}
      data-cleverhans-suggest={props.suggestionId}
      data-status={suggestion.status}
    >
      <SuggestButton suggestion={suggestion} label={props.label ?? "Suggest"} />
      <SuggestNote suggestion={suggestion} />
      {suggestion.proposals.length > 0 && (
        <div className="ch-suggest-proposals">
          {suggestion.proposals.map((view) => (
            <BlockRouter
              key={view.proposal.proposal_id}
              proposalId={view.proposal.proposal_id}
              components={components}
            />
          ))}
        </div>
      )}
    </div>
  );
}
