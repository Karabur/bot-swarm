import { useRef, useState, type ReactNode } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  SessionId,
  SubagentTreeNode,
  WorktreeActionOutcome,
  WorktreeDiffResponse,
  WorldSession,
} from "../../types.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { errorMessage } from "../../utils/errors.js";
import { WorkflowDagView } from "../dag/WorkflowDagView.js";
import "./SessionInspector.css";

export interface SessionInspectorProps {
  /** The session to inspect. */
  sessionId?: SessionId;
}

type InspectorAction = "cancel" | "merge" | "discard";

interface InspectorActionResult {
  action: InspectorAction;
  ok: boolean;
  text: string;
  outcome?: WorktreeActionOutcome;
}

const ROOT_CLASS = "bs-root bs-panel bs-col bs-session-inspector";

const CONFIRM_TEXT: Record<InspectorAction, { question: string; button: string }> = {
  cancel: {
    question: "Cancel this session? The agent stops; its worktree is kept.",
    button: "Yes, cancel session",
  },
  merge: {
    question: "Merge the task branch into the repository HEAD? This changes your branch.",
    button: "Yes, merge",
  },
  discard: {
    question:
      "Discard this task's work? The worktree and its branch are deleted, uncommitted changes included. Nothing is merged. This cannot be undone.",
    button: "Yes, discard",
  },
};

function failedAction(action: InspectorAction, err: unknown): InspectorActionResult {
  const reason = errorMessage(err);
  const text: Record<InspectorAction, string> = {
    cancel: `Cancel failed: ${reason}`,
    merge: `Merge failed: ${reason}. Nothing was merged; the worktree is unchanged.`,
    discard: `Discard failed: ${reason}. The worktree was kept.`,
  };
  return { action, ok: false, text: text[action] };
}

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
  // Keyed per session so draft, diff, and result never leak across sessions.
  return <InspectorPanel key={session.id} session={session} />;
}

function InspectorPanel({ session }: { session: WorldSession }): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const [busy, setBusy] = useState(false);
  const [pendingConfirm, setPendingConfirm] = useState<InspectorAction | null>(null);
  const [result, setResult] = useState<InspectorActionResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [diff, setDiff] = useState<WorktreeDiffResponse | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [steerDraft, setSteerDraft] = useState("");
  const diffTokenRef = useRef(0);

  async function loadDiff(): Promise<void> {
    const token = ++diffTokenRef.current;
    setDiffLoading(true);
    setError(null);
    try {
      const data = await client.worktree_get_diff({ session_id: session.id });
      if (diffTokenRef.current === token) setDiff(data);
    } catch (err) {
      if (diffTokenRef.current === token) setError(errorMessage(err));
    } finally {
      if (diffTokenRef.current === token) setDiffLoading(false);
    }
  }

  async function steer(): Promise<void> {
    const instruction = steerDraft.trim();
    if (!instruction) return;
    setBusy(true);
    setError(null);
    try {
      await client.session_steer({ session_id: session.id, instruction });
      setSteerDraft("");
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  function requestAction(action: InspectorAction): void {
    if (busy) return;
    setPendingConfirm(action);
    setResult(null);
  }

  async function confirmPending(): Promise<void> {
    const action = pendingConfirm;
    setPendingConfirm(null);
    if (!action) return;
    setBusy(true);
    setError(null);
    try {
      if (action === "cancel") {
        await client.session_cancel({ session_id: session.id });
        setResult({ action, ok: true, text: "Session cancelled." });
      } else if (action === "merge") {
        const res = await client.worktree_merge({ session_id: session.id, cleanup: true });
        setResult({ action, ok: res.outcome === "merged", text: res.message, outcome: res.outcome });
      } else {
        const res = await client.worktree_discard({ session_id: session.id });
        setResult({ action, ok: res.outcome === "discarded", text: res.message, outcome: res.outcome });
        diffTokenRef.current += 1;
        setDiff(null);
        setDiffLoading(false);
      }
    } catch (err) {
      setResult(failedAction(action, err));
    } finally {
      setBusy(false);
    }
  }

  const subagents = world.getSubagentTree(session.id);
  const changedFiles = diff?.changed_files ?? [];
  const confirmCopy = pendingConfirm ? CONFIRM_TEXT[pendingConfirm] : null;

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
            disabled={busy}
            onClick={() => requestAction("cancel")}
          >
            Cancel
          </button>
        </div>
      </div>

      <div className="bs-row">
        <input
          type="text"
          className="bs-input"
          placeholder="Send live steer instruction to running session..."
          data-field="steer-input"
          value={steerDraft}
          onChange={(ev) => setSteerDraft(ev.target.value)}
        />
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="steer-session"
          onClick={() => void steer()}
        >
          Steer
        </button>
      </div>

      {session.dag_steps.length > 0 && <WorkflowDagView steps={session.dag_steps} />}

      {subagents.length > 0 && (
        <div className="bs-col">
          <div className="bs-title">Subagents</div>
          {subagents.map((node) => (
            <SubagentNode key={node.subagent.id} node={node} />
          ))}
        </div>
      )}

      {session.worktree_branch && (
        <>
          <div className="bs-row">
            <span className="bs-badge">{`worktree: ${session.worktree_branch}`}</span>
            <button type="button" className="bs-btn" data-action="load-diff" onClick={() => void loadDiff()}>
              {diffLoading ? "Loading diff..." : "View Diff"}
            </button>
            <button
              type="button"
              className="bs-btn bs-btn-success"
              data-action="merge-worktree"
              disabled={busy}
              onClick={() => requestAction("merge")}
            >
              {busy ? "Working..." : "Merge Worktree"}
            </button>
            <button
              type="button"
              className="bs-btn bs-btn-danger"
              data-action="discard-worktree"
              disabled={busy}
              onClick={() => requestAction("discard")}
            >
              Discard
            </button>
          </div>
          {diff && (
            <>
              <div className="bs-muted" data-testid="worktree-changed-files">
                {changedFiles.length === 0
                  ? "No changed files."
                  : `${changedFiles.length} changed: ${changedFiles.join(", ")}`}
              </div>
              <pre className="bs-diff-box" data-testid="worktree-diff">
                {diff.unified_diff || "(empty diff)"}
              </pre>
            </>
          )}
        </>
      )}

      {pendingConfirm && confirmCopy && (
        <div
          className="bs-col bs-confirm"
          role="alertdialog"
          data-confirm={pendingConfirm}
          aria-label={confirmCopy.question}
        >
          <div>{confirmCopy.question}</div>
          <div className="bs-row">
            <button
              type="button"
              className={pendingConfirm === "merge" ? "bs-btn bs-btn-success" : "bs-btn bs-btn-danger"}
              data-action="confirm-action"
              onClick={() => void confirmPending()}
            >
              {confirmCopy.button}
            </button>
            <button
              type="button"
              className="bs-btn"
              data-action="dismiss-confirm"
              onClick={() => setPendingConfirm(null)}
            >
              Back
            </button>
          </div>
        </div>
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
      {error && <div className="bs-error">{error}</div>}
    </div>
  );
}

function SubagentNode({ node }: { node: SubagentTreeNode }): ReactNode {
  const { subagent, children } = node;
  return (
    <div className="bs-tree-node" data-subagent-id={subagent.id}>
      <div className="bs-row">
        <StatusDot state={subagent.state} />
        <strong>{subagent.role}</strong>
        <span className="bs-badge">{subagent.state}</span>
        <span className="bs-muted">{subagent.activity}</span>
      </div>
      {children.map((child) => (
        <SubagentNode key={child.subagent.id} node={child} />
      ))}
    </div>
  );
}
