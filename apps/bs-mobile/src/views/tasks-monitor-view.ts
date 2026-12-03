import {
  escapeHtml,
  formatTime,
  isSessionActive,
  type MobileStore,
} from "../state.js";
import type { DagStepStatus, DagStepView, RemoteSessionControlAction } from "../types.js";
import { errorText, markView, rerenderIfShown } from "./view-utils.js";

export interface TasksMonitorDraft {
  steerBySession: Record<string, string>;
  /** The action in flight per session; its buttons are disabled until it ends. */
  pendingBySession: Record<string, RemoteSessionControlAction["kind"]>;
  errorBySession: Record<string, string>;
}

export function createTasksMonitorDraft(): TasksMonitorDraft {
  return { steerBySession: {}, pendingBySession: {}, errorBySession: {} };
}

function stepIcon(status: DagStepStatus): string {
  switch (status) {
    case "completed":
      return "✓";
    case "running":
      return "◉";
    case "failed":
      return "✕";
    case "skipped":
      return "⊘";
    case "pending":
      return "○";
  }
}

function renderDagSteps(steps: DagStepView[]): string {
  if (!steps || steps.length === 0) {
    return "";
  }
  const items = steps
    .map((step) => {
      const iterBadge =
        step.iteration > 1
          ? `<span class="badge">×${escapeHtml(step.iteration)}</span>`
          : "";
      return `
        <li class="dag-step" data-dag-step="${escapeHtml(step.step_id)}" data-step-status="${escapeHtml(step.status)}">
          <div class="row" style="min-width:0">
            <span class="dag-step-status dag-step-${escapeHtml(step.status)}">${stepIcon(step.status)}</span>
            <span>${escapeHtml(step.label)}</span>
          </div>
          <div class="row">
            ${iterBadge}
            <span class="muted">${escapeHtml(step.status)}</span>
          </div>
        </li>
      `;
    })
    .join("");
  return `<ul class="dag-steps" data-role="dag-steps">${items}</ul>`;
}

export function renderTasksMonitorView(
  container: HTMLElement,
  store: MobileStore,
  draft: TasksMonitorDraft = createTasksMonitorDraft(),
): void {
  const state = store.getState();
  const nodeNameById = new Map(
    state.snapshot.nodes.map((n) => [n.id, n.name]),
  );

  const sessions = state.snapshot.sessions
    .filter((s) => s.kind === "task" || s.kind === "automation")
    .slice()
    .sort((a, b) => {
      const aActive = isSessionActive(a.state) ? 0 : 1;
      const bActive = isSessionActive(b.state) ? 0 : 1;
      if (aActive !== bActive) {
        return aActive - bActive;
      }
      return b.updated_at_ms - a.updated_at_ms;
    });

  const runningCount = store.getRunningTaskCount();

  const cardsHtml =
    sessions.length === 0
      ? `<div class="card" data-role="tasks-empty"><p class="muted" style="margin:0">No task or automation sessions yet. Spin off a task from Chat or tap <strong>+ Run...</strong> to launch a workflow.</p></div>`
      : sessions
          .map((session) => {
            const nodeName =
              nodeNameById.get(session.node_id) ?? session.node_id;
            const active = isSessionActive(session.state);
            const subagents = state.snapshot.subagents.filter(
              (sub) => sub.session_id === session.id,
            );
            const activeSubagents = subagents.filter((sub) =>
              isSessionActive(sub.state),
            );
            const subagentRoles = activeSubagents
              .map((sub) => sub.role)
              .filter(Boolean);
            const pct =
              typeof session.progress === "number"
                ? Math.max(0, Math.min(100, Math.round(session.progress * 100)))
                : null;
            const steerVal = draft.steerBySession[session.id] ?? "";
            const canMerge =
              Boolean(session.worktree_branch) &&
              session.state === "completed";
            const pending = draft.pendingBySession[session.id];
            const disabledAttr = pending ? "disabled" : "";
            const actionError = draft.errorBySession[session.id];

            return `
              <article class="card" data-session-id="${escapeHtml(session.id)}" data-session-kind="${escapeHtml(session.kind)}">
                <div class="row-between">
                  <div>
                    <strong>${escapeHtml(session.title)}</strong>
                    <div class="muted mono">${escapeHtml(session.id)} · ${escapeHtml(formatTime(session.updated_at_ms))}</div>
                  </div>
                  <span class="badge badge-accent">${escapeHtml(nodeName)}</span>
                </div>

                <div class="row-wrap" style="margin-top:8px">
                  <span class="badge">${escapeHtml(session.kind)}</span>
                  <span class="badge ${active ? "badge-online" : session.state === "failed" ? "badge-offline" : ""}" data-session-state="${escapeHtml(session.state)}">
                    ${escapeHtml(session.state)}
                  </span>
                  <span class="badge">${escapeHtml(session.activity)}</span>
                  <span class="badge" data-role="subagent-count">
                    ${subagents.length} ${subagents.length === 1 ? "subagent" : "subagents"}${subagentRoles.length > 0 ? ` (${escapeHtml(subagentRoles.join(", "))})` : ""}
                  </span>
                  ${
                    session.worktree_branch
                      ? `<span class="badge mono" data-role="worktree-branch">${escapeHtml(session.worktree_branch)}</span>`
                      : ""
                  }
                </div>

                ${
                  pct !== null
                    ? `
                      <div style="margin-top:8px">
                        <div class="row-between muted" style="font-size:12px;margin-bottom:3px">
                          <span>Progress</span>
                          <span>${pct}%</span>
                        </div>
                        <div class="progress-track">
                          <div class="progress-fill" style="width:${pct}%"></div>
                        </div>
                      </div>
                    `
                    : ""
                }

                ${renderDagSteps(session.dag_steps)}

                ${actionError ? `<div class="error-banner" style="margin-top:10px" data-role="session-action-error">${escapeHtml(actionError)}</div>` : ""}

                ${
                  active
                    ? `
                      <form class="row" style="margin-top:10px" data-form="steer-session" data-node-id="${escapeHtml(session.node_id)}" data-session-id="${escapeHtml(session.id)}">
                        <input
                          type="text"
                          class="input"
                          data-steer-input="${escapeHtml(session.id)}"
                          placeholder="Steer active task…"
                          value="${escapeHtml(steerVal)}"
                        />
                        <button
                          type="submit"
                          class="btn btn-primary btn-sm"
                          data-action="steer-session"
                          data-node-id="${escapeHtml(session.node_id)}"
                          data-session-id="${escapeHtml(session.id)}"
                          ${disabledAttr}
                        >
                          ${pending === "steer" ? "Steering…" : "Steer"}
                        </button>
                        <button
                          type="button"
                          class="btn btn-danger btn-sm"
                          data-action="cancel-session"
                          data-node-id="${escapeHtml(session.node_id)}"
                          data-session-id="${escapeHtml(session.id)}"
                          ${disabledAttr}
                        >
                          ${pending === "cancel" ? "Cancelling…" : "Cancel"}
                        </button>
                      </form>
                    `
                    : ""
                }

                ${
                  canMerge
                    ? `
                      <div class="row" style="justify-content:flex-end;margin-top:10px">
                        <button
                          type="button"
                          class="btn btn-success btn-sm"
                          data-action="merge-worktree"
                          data-node-id="${escapeHtml(session.node_id)}"
                          data-session-id="${escapeHtml(session.id)}"
                          ${disabledAttr}
                        >
                          ${pending === "merge_worktree" ? "Merging…" : `1-Click Merge Branch (${escapeHtml(session.worktree_branch ?? "")})`}
                        </button>
                      </div>
                    `
                    : ""
                }
              </article>
            `;
          })
          .join("");

  markView(container, "tasks");
  const rerender = (): void =>
    rerenderIfShown(container, "tasks", () => renderTasksMonitorView(container, store, draft));

  /**
   * Runs one session action with its buttons disabled. Returns true on success; on failure the
   * error shows on the card and the caller keeps its input.
   */
  const runAction = async (
    nodeId: string,
    sessionId: string,
    action: RemoteSessionControlAction,
  ): Promise<boolean> => {
    if (draft.pendingBySession[sessionId]) {
      return false;
    }
    draft.pendingBySession[sessionId] = action.kind;
    delete draft.errorBySession[sessionId];
    rerender();
    try {
      await store.controlSession(nodeId, sessionId, action);
      return true;
    } catch (err) {
      draft.errorBySession[sessionId] = errorText(err);
      return false;
    } finally {
      delete draft.pendingBySession[sessionId];
      rerender();
    }
  };

  container.innerHTML = `
    <div class="row-between" style="margin-bottom:10px">
      <div>
        <h2 style="margin:0;font-size:18px">Tasks &amp; Automations</h2>
        <div class="muted">${runningCount} running · ${sessions.length} total</div>
      </div>
      <button type="button" class="btn btn-sm" data-action="refresh-tasks">Refresh</button>
    </div>

    ${cardsHtml}
  `;

  container
    .querySelector('[data-action="refresh-tasks"]')
    ?.addEventListener("click", async () => {
      await store.refreshAll();
    });

  container
    .querySelectorAll<HTMLInputElement>("[data-steer-input]")
    .forEach((input) => {
      input.addEventListener("input", () => {
        const sid = input.dataset.steerInput;
        if (sid) {
          draft.steerBySession[sid] = input.value;
        }
      });
    });

  container
    .querySelectorAll<HTMLFormElement>('[data-form="steer-session"]')
    .forEach((form) => {
      form.addEventListener("submit", async (ev) => {
        ev.preventDefault();
        const nodeId = form.dataset.nodeId;
        const sessionId = form.dataset.sessionId;
        if (!nodeId || !sessionId) {
          return;
        }
        const input = form.querySelector<HTMLInputElement>("[data-steer-input]");
        const message = (input?.value ?? draft.steerBySession[sessionId] ?? "").trim();
        if (!message) {
          return;
        }
        draft.steerBySession[sessionId] = input?.value ?? message;
        const ok = await runAction(nodeId, sessionId, { kind: "steer", message });
        // Keep the steer text on failure so the user can retry.
        if (ok && (draft.steerBySession[sessionId] ?? "").trim() === message) {
          delete draft.steerBySession[sessionId];
          rerender();
        }
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="cancel-session"]')
    .forEach((btn) => {
      btn.addEventListener("click", async () => {
        const nodeId = btn.dataset.nodeId;
        const sessionId = btn.dataset.sessionId;
        if (!nodeId || !sessionId) {
          return;
        }
        await runAction(nodeId, sessionId, { kind: "cancel" });
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="merge-worktree"]')
    .forEach((btn) => {
      btn.addEventListener("click", async () => {
        const nodeId = btn.dataset.nodeId;
        const sessionId = btn.dataset.sessionId;
        if (!nodeId || !sessionId) {
          return;
        }
        await runAction(nodeId, sessionId, { kind: "merge_worktree" });
      });
    });
}
