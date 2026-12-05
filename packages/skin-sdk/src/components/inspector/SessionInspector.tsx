import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { SessionId, WorldSession } from "../../types.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { WorkflowDagView } from "../dag/WorkflowDagView.js";
import { ConfirmAction } from "./ConfirmAction.js";
import { SteerBar } from "./SteerBar.js";
import { SubagentTree } from "./SubagentTree.js";
import { WorktreeBar } from "./WorktreeBar.js";
import { useInspectorActions } from "./useInspectorActions.js";
import "./SessionInspector.css";

export interface SessionInspectorProps {
  /** The session to inspect. */
  sessionId?: SessionId;
}

const ROOT_CLASS = "bs-root bs-panel bs-col bs-session-inspector";

/**
 * One session in detail: its state, live Steer and Cancel, the workflow DAG, the subagent
 * tree, and the worktree with its diff, Merge and Discard.
 */
export function SessionInspector({ sessionId }: SessionInspectorProps): ReactNode {
  const world = useWorld();
  const session = sessionId ? world.getSession(sessionId) : undefined;
  if (!session) {
    return (
      <div className={ROOT_CLASS}>
        <div className="bs-muted">
          {sessionId ? `Session "${sessionId}" not found.` : "Select a session to inspect."}
        </div>
      </div>
    );
  }
  // The key gives each session its own state: no draft, diff or result of another session.
  return <InspectorPanel key={session.id} session={session} />;
}

function InspectorPanel({ session }: { session: WorldSession }): ReactNode {
  const actions = useInspectorActions(session.id);
  const { result } = actions;

  return (
    <div className={ROOT_CLASS}>
      <div className="bs-header">
        <div className="bs-row">
          <StatusDot state={session.state} />
          <h3 className="bs-title">{session.title}</h3>
        </div>
        <div className="bs-row">
          <span className="bs-badge">{session.kind}</span>
          <span className="bs-badge">{session.state}</span>
          <button
            type="button"
            className="bs-btn bs-btn-danger"
            data-action="cancel-session"
            disabled={actions.busy}
            onClick={() => actions.requestAction("cancel")}
          >
            Cancel
          </button>
        </div>
      </div>

      <SteerBar onSteer={actions.steer} />
      {session.dag_steps.length > 0 && <WorkflowDagView steps={session.dag_steps} />}
      <SubagentTree sessionId={session.id} />
      {session.worktree_branch && (
        <WorktreeBar
          branch={session.worktree_branch}
          busy={actions.busy}
          diff={actions.diff}
          onRequestAction={actions.requestAction}
        />
      )}

      {actions.pendingConfirm && (
        <ConfirmAction
          action={actions.pendingConfirm}
          onConfirm={() => void actions.confirmPending()}
          onDismiss={actions.dismissConfirm}
        />
      )}
      {result && (
        <div
          className="bs-badge bs-action-result"
          role="status"
          data-testid="action-result"
          data-action-result={result.action}
          data-ok={result.ok}
          data-outcome={result.outcome}
        >
          {result.text}
        </div>
      )}
      {actions.error && <div className="bs-error">{actions.error}</div>}
    </div>
  );
}
