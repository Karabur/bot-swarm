import type { ReactNode } from "react";
import type { WorldSession } from "../../types.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { isRunning } from "./session-state.js";
import type { RailAction, RailActionState } from "./useRailActions.js";

export interface SessionCardProps {
  session: WorldSession;
  selected: boolean;
  /** State of the card's inline Stop / Merge action. */
  action: RailActionState;
  onSelect: () => void;
  /** The user clicked Stop or Merge. The first click arms the action, the second runs it. */
  onAction: (action: RailAction) => void;
}

/** One task in the rail: title, state, branch, progress and an inline Stop or Merge. */
export function SessionCard(props: SessionCardProps): ReactNode {
  const { session, selected, action } = props;
  const { result } = action;
  const branch = session.worktree_branch;
  const canMerge = session.state === "completed" && Boolean(branch);

  return (
    // A div, not a button: the Stop / Merge buttons inside must be real buttons too.
    <div
      className="bs-session-card"
      data-session-id={session.id}
      data-selected={selected}
      onClick={props.onSelect}
    >
      <div className="bs-session-top">
        {/* For the keyboard. It has no handler of its own: its click goes up to the card. */}
        <button type="button" className="bs-session-select bs-session-title" aria-pressed={selected}>
          <StatusDot state={session.state} />
          <span>{session.title}</span>
        </button>
        <div className="bs-row">
          {isRunning(session.state) ? (
            <ActionButton action="stop" title="Cancel task" state={action} onAction={props.onAction} />
          ) : (
            canMerge && (
              <ActionButton
                action="merge"
                title={`Merge ${branch}`}
                state={action}
                onAction={props.onAction}
              />
            )
          )}
        </div>
      </div>
      <div className="bs-session-meta" data-testid="session-meta">
        {/* In the "Completed" group the state is plain; failed / cancelled still say so. */}
        <span>
          {session.state === "completed"
            ? session.kind
            : `${session.kind} · ${session.state.replace(/_/g, " ")}`}
        </span>
        {branch && <span>{branch}</span>}
      </div>
      {result && (
        <div className="bs-rail-result" role="status" data-testid="rail-result" data-ok={result.ok}>
          {result.text}
        </div>
      )}
      {typeof session.progress === "number" && (
        <div className="bs-progress-track">
          <div className="bs-progress-fill" style={{ width: `${percent(session.progress)}%` }} />
        </div>
      )}
    </div>
  );
}

/** A 0..1 fraction as a whole percent between 0 and 100. */
function percent(fraction: number): number {
  return Math.max(0, Math.min(100, Math.round(fraction * 100)));
}

const ACTION_LABEL: Record<RailAction, string> = { stop: "Stop", merge: "Merge" };

function ActionButton(props: {
  action: RailAction;
  /** What the action does, for the tooltip and for screen readers. */
  title: string;
  state: RailActionState;
  onAction: (action: RailAction) => void;
}): ReactNode {
  const { action, title, state } = props;
  const label = ACTION_LABEL[action];
  const confirming = state.confirming === action;
  return (
    <button
      type="button"
      className={action === "merge" ? "bs-inline-btn bs-inline-merge" : "bs-inline-btn"}
      title={title}
      aria-label={confirming ? `Confirm: ${title}` : title}
      data-action={`${action}-session`}
      data-confirming={confirming}
      disabled={Boolean(state.busy)}
      onClick={(ev) => {
        // The card must not take this click as a selection.
        ev.stopPropagation();
        props.onAction(action);
      }}
    >
      {state.busy === action ? "…" : confirming ? `Confirm ${label.toLowerCase()}?` : label}
    </button>
  );
}
