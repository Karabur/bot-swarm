import { useState, type ReactNode } from "react";

export interface FinishedTasksProps {
  /** The number of finished tasks. */
  count: number;
  /** How many of them failed. */
  failed: number;
  /** The cards of the finished tasks. They show only while the group is open. */
  children: ReactNode;
}

/** Finished tasks sit in one collapsed group at the end of the rail. */
export function FinishedTasks({ count, failed, children }: FinishedTasksProps): ReactNode {
  const [expanded, setExpanded] = useState(false);
  if (count === 0) return null;
  return (
    <div className="bs-rail-done" data-testid="rail-done">
      <button
        type="button"
        className="bs-rail-done-toggle"
        data-action="toggle-finished"
        aria-expanded={expanded}
        onClick={() => setExpanded((value) => !value)}
      >
        <span className="bs-rail-done-chevron" aria-hidden="true">
          ›
        </span>
        <span className="bs-rail-done-label">{`Completed (${count})`}</span>
        {failed > 0 && <span className="bs-rail-done-failed">{`${failed} failed`}</span>}
      </button>
      {expanded && children}
    </div>
  );
}
