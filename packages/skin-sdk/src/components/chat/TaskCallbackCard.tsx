import type { ReactNode } from "react";
import type { SessionId, TaskCallbackEvent } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { StatusDot } from "../../ui/StatusDot.js";

export interface TaskCallbackCardProps {
  callback: TaskCallbackEvent;
  /** The user asked to see the Task. */
  onInspectSession?: (sessionId: SessionId) => void;
}

/** The card under a "Task Completed" message: the Task, its state and its branch. */
export function TaskCallbackCard({ callback, onInspectSession }: TaskCallbackCardProps): ReactNode {
  return (
    <div className="bs-callback-card" data-task-callback={callback.task_session_id}>
      <div className="bs-row">
        <StatusDot state={callback.status} />
        <strong>{callback.title}</strong>
        <span className="bs-badge">{callback.status}</span>
      </div>
      {callback.worktree_branch && (
        <span className="bs-muted">Branch: {callback.worktree_branch}</span>
      )}
      <div className="bs-row">
        <button
          type="button"
          className="bs-ghost-action bs-with-icon"
          data-action="inspect-callback"
          onClick={() => onInspectSession?.(callback.task_session_id)}
        >
          Inspect Task
          <Icon name="arrow-right" />
        </button>
      </div>
    </div>
  );
}
