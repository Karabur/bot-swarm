import type { ReactNode } from "react";
import type { InspectorAction } from "./inspector-actions.js";
import type { WorktreeDiff } from "./useWorktreeDiff.js";

export interface WorktreeBarProps {
  /** The branch of the session's worktree. */
  branch: string;
  /** True while an action runs: Merge and Discard are disabled. */
  busy: boolean;
  diff: WorktreeDiff;
  /** The user chose Merge or Discard. The action must ask for confirmation first. */
  onRequestAction: (action: InspectorAction) => void;
}

/** The worktree of a session: its branch, View Diff / Merge / Discard, and the loaded diff. */
export function WorktreeBar({ branch, busy, diff, onRequestAction }: WorktreeBarProps): ReactNode {
  const files = diff.data?.changed_files ?? [];
  return (
    <>
      <div className="bs-row">
        <span className="bs-badge">{`worktree: ${branch}`}</span>
        <button type="button" className="bs-btn" data-action="load-diff" onClick={diff.load}>
          {diff.loading ? "Loading diff..." : "View Diff"}
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-success"
          data-action="merge-worktree"
          disabled={busy}
          onClick={() => onRequestAction("merge")}
        >
          {busy ? "Working..." : "Merge Worktree"}
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-danger"
          data-action="discard-worktree"
          disabled={busy}
          onClick={() => onRequestAction("discard")}
        >
          Discard
        </button>
      </div>
      {diff.data && (
        <>
          <div className="bs-muted" data-testid="worktree-changed-files">
            {files.length === 0
              ? "No changed files."
              : `${files.length} changed: ${files.join(", ")}`}
          </div>
          <pre className="bs-diff-box" data-testid="worktree-diff">
            {diff.data.unified_diff || "(empty diff)"}
          </pre>
        </>
      )}
    </>
  );
}
