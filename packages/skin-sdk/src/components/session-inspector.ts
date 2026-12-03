import { BsElement } from "../base-element.js";
import type {
  SessionId,
  SubagentTreeNode,
  WorktreeDiffResponse,
  WorktreeMergeResponse,
} from "../types.js";
import { clearElement, el } from "../utils/dom.js";
import { BsWorkflowDagView } from "./workflow-dag-view.js";

const EXTRA_CSS = `
.bs-tree-node {
  padding-left: 14px;
  border-left: 1px solid var(--bs-border, #2c3344);
  margin-top: 6px;
}
.bs-confirm {
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: 6px;
  padding: 8px;
  gap: 8px;
}
.bs-action-result[data-ok="false"] { color: var(--bs-danger, #ff6b6b); }
.bs-diff-box {
  background: var(--bs-bg, #0f1117);
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: 6px;
  padding: 8px;
  font-family: var(--bs-font-mono, ui-monospace, monospace);
  font-size: 11px;
  white-space: pre-wrap;
  max-height: 240px;
  overflow: auto;
}
`;

/** An inspector action that asks for confirmation first. */
export type InspectorAction = "cancel" | "merge" | "discard";

/** Result line of the last inspector action. */
export interface InspectorActionResult {
  action: InspectorAction;
  ok: boolean;
  text: string;
}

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

/** `<bs-session-inspector>` — session details, subagent tree, Steer/Cancel, DAG, and Worktree Diff & Merge. */
export class BsSessionInspector extends BsElement {
  static readonly tagName = "bs-session-inspector";

  private _sessionId?: SessionId;
  private steerDraft = "";
  private diffData: WorktreeDiffResponse | null = null;
  private mergeResult: WorktreeMergeResponse | null = null;
  /** Action waiting for the user's confirmation. */
  private pendingConfirm: InspectorAction | null = null;
  private actionResult: InspectorActionResult | null = null;
  private loadingDiff = false;
  private busy = false;
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get sessionId(): SessionId | undefined {
    return this._sessionId;
  }

  set sessionId(val: SessionId | undefined) {
    if (this._sessionId !== val) {
      this._sessionId = val;
      this.diffData = null;
      this.mergeResult = null;
      this.pendingConfirm = null;
      this.actionResult = null;
      this.errorMsg = null;
    }
    this.render();
  }

  private async handleSteer(): Promise<void> {
    if (!this._sessionId || !this.steerDraft.trim()) return;
    this.busy = true;
    this.errorMsg = null;
    try {
      await this.client.session_steer({
        session_id: this._sessionId,
        instruction: this.steerDraft.trim(),
      });
      this.emitEvent("bs-session-steered", {
        sessionId: this._sessionId,
        instruction: this.steerDraft.trim(),
      });
      this.steerDraft = "";
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  /** Asks for confirmation before `action` runs (see `confirmPending`). */
  requestAction(action: InspectorAction): void {
    if (this.busy) return;
    this.pendingConfirm = action;
    this.actionResult = null;
    this.render();
  }

  private async confirmPending(): Promise<void> {
    const action = this.pendingConfirm;
    this.pendingConfirm = null;
    if (action === "cancel") await this.handleCancel();
    else if (action === "merge") await this.handleMerge();
    else if (action === "discard") await this.handleDiscard();
    else this.render();
  }

  private static errorText(err: unknown): string {
    return err instanceof Error ? err.message : String(err);
  }

  private async handleCancel(): Promise<void> {
    if (!this._sessionId) return;
    this.busy = true;
    this.errorMsg = null;
    this.render();
    try {
      await this.client.session_cancel({ session_id: this._sessionId });
      this.actionResult = { action: "cancel", ok: true, text: "Session cancelled." };
      this.emitEvent("bs-session-cancelled", { sessionId: this._sessionId });
    } catch (err) {
      this.actionResult = {
        action: "cancel",
        ok: false,
        text: `Cancel failed: ${BsSessionInspector.errorText(err)}`,
      };
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private async handleLoadDiff(): Promise<void> {
    if (!this._sessionId) return;
    this.loadingDiff = true;
    this.errorMsg = null;
    this.render();
    try {
      this.diffData = await this.client.worktree_get_diff({
        session_id: this._sessionId,
      });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.loadingDiff = false;
      this.render();
    }
  }

  private async handleMerge(): Promise<void> {
    if (!this._sessionId) return;
    this.busy = true;
    this.errorMsg = null;
    this.mergeResult = null;
    this.render();
    try {
      const res = await this.client.worktree_merge({
        session_id: this._sessionId,
        cleanup: true,
      });
      this.mergeResult = res;
      // A conflict or an empty branch is a result, not a success: say so plainly.
      this.actionResult = { action: "merge", ok: res.outcome === "merged", text: res.message };
      this.emitEvent("bs-worktree-merged", {
        sessionId: this._sessionId,
        result: res,
      });
    } catch (err) {
      this.actionResult = {
        action: "merge",
        ok: false,
        text: `Merge failed: ${BsSessionInspector.errorText(err)}. Nothing was merged; the worktree is unchanged.`,
      };
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private async handleDiscard(): Promise<void> {
    if (!this._sessionId) return;
    this.busy = true;
    this.errorMsg = null;
    this.mergeResult = null;
    this.render();
    try {
      const res = await this.client.worktree_discard({ session_id: this._sessionId });
      this.mergeResult = res;
      this.diffData = null;
      this.actionResult = { action: "discard", ok: res.outcome === "discarded", text: res.message };
      this.emitEvent("bs-worktree-discarded", {
        sessionId: this._sessionId,
        result: res,
      });
    } catch (err) {
      this.actionResult = {
        action: "discard",
        ok: false,
        text: `Discard failed: ${BsSessionInspector.errorText(err)}. The worktree was kept.`,
      };
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private renderConfirm(action: InspectorAction): HTMLElement {
    const copy = CONFIRM_TEXT[action];
    return el(
      "div",
      {
        className: "bs-col bs-confirm",
        attrs: { role: "alertdialog", "data-confirm": action, "aria-label": copy.question },
      },
      [
        el("div", { text: copy.question }),
        el("div", { className: "bs-row" }, [
          el("button", {
            className: action === "merge" ? "bs-btn bs-btn-success" : "bs-btn bs-btn-danger",
            text: copy.button,
            attrs: { type: "button", "data-action": "confirm-action" },
            onClick: () => void this.confirmPending(),
          }),
          el("button", {
            className: "bs-btn",
            text: "Back",
            attrs: { type: "button", "data-action": "dismiss-confirm" },
            onClick: () => {
              this.pendingConfirm = null;
              this.render();
            },
          }),
        ]),
      ],
    );
  }

  private renderSubagentNode(node: SubagentTreeNode): HTMLElement {
    const wrap = el("div", {
      className: "bs-tree-node",
      attrs: { "data-subagent-id": node.subagent.id },
    });
    wrap.appendChild(
      el("div", { className: "bs-row" }, [
        el("span", { className: `bs-dot bs-dot-${node.subagent.state}` }),
        el("strong", { text: node.subagent.role }),
        el("span", { className: "bs-badge", text: node.subagent.state }),
        el("span", { className: "bs-muted", text: node.subagent.activity }),
      ]),
    );
    for (const child of node.children) {
      wrap.appendChild(this.renderSubagentNode(child));
    }
    return wrap;
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-col" });
    const session = this._sessionId
      ? this.store.getSession(this._sessionId)
      : undefined;

    if (!session) {
      panel.appendChild(
        el("div", {
          className: "bs-muted",
          text: this._sessionId
            ? `Session "${this._sessionId}" not found.`
            : "Select a session to inspect.",
        }),
      );
      this.bodyEl.appendChild(panel);
      return;
    }

    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("div", { className: "bs-row" }, [
          el("span", { className: `bs-dot bs-dot-${session.state}` }),
          el("h3", { className: "bs-title", text: session.title }),
        ]),
        el("div", { className: "bs-row" }, [
          el("span", { className: "bs-badge", text: session.kind }),
          el("span", { className: "bs-badge", text: session.state }),
          el("button", {
            className: "bs-btn bs-btn-danger",
            text: "Cancel",
            attrs: {
              type: "button",
              "data-action": "cancel-session",
              ...(this.busy ? { disabled: "" } : {}),
            },
            onClick: () => this.requestAction("cancel"),
          }),
        ]),
      ]),
    );

    // Live Steer bar
    const steerInput = el("input", {
      className: "bs-input",
      attrs: {
        type: "text",
        placeholder: "Send live steer instruction to running session...",
        "data-field": "steer-input",
      },
    });
    steerInput.value = this.steerDraft;
    steerInput.addEventListener("input", () => {
      this.steerDraft = steerInput.value;
    });
    panel.appendChild(
      el("div", { className: "bs-row" }, [
        steerInput,
        el("button", {
          className: "bs-btn bs-btn-primary",
          text: "Steer",
          attrs: { type: "button", "data-action": "steer-session" },
          onClick: () => void this.handleSteer(),
        }),
      ]),
    );

    // Workflow DAG view if steps exist
    if (session.dag_steps.length > 0) {
      const dag = new BsWorkflowDagView();
      dag.store = this.store;
      dag.steps = session.dag_steps;
      panel.appendChild(dag);
    }

    // Nested Subagent tree
    const tree = this.store.getSubagentTree(session.id);
    if (tree.length > 0) {
      const treeBox = el("div", { className: "bs-col" }, [
        el("div", { className: "bs-title", text: "Subagents" }),
      ]);
      for (const rootNode of tree) {
        treeBox.appendChild(this.renderSubagentNode(rootNode));
      }
      panel.appendChild(treeBox);
    }

    // Worktree diff & merge bar
    if (session.worktree_branch) {
      panel.appendChild(
        el("div", { className: "bs-row" }, [
          el("span", {
            className: "bs-badge",
            text: `worktree: ${session.worktree_branch}`,
          }),
          el("button", {
            className: "bs-btn",
            text: this.loadingDiff ? "Loading diff..." : "View Diff",
            attrs: { type: "button", "data-action": "load-diff" },
            onClick: () => void this.handleLoadDiff(),
          }),
          el("button", {
            className: "bs-btn bs-btn-success",
            text: this.busy ? "Working..." : "Merge Worktree",
            attrs: {
              type: "button",
              "data-action": "merge-worktree",
              ...(this.busy ? { disabled: "" } : {}),
            },
            onClick: () => this.requestAction("merge"),
          }),
          el("button", {
            className: "bs-btn bs-btn-danger",
            text: "Discard",
            attrs: {
              type: "button",
              "data-action": "discard-worktree",
              ...(this.busy ? { disabled: "" } : {}),
            },
            onClick: () => this.requestAction("discard"),
          }),
        ]),
      );

      if (this.diffData) {
        const files = this.diffData.changed_files;
        panel.appendChild(
          el("div", {
            className: "bs-muted",
            text:
              files.length === 0
                ? "No changed files."
                : `${files.length} changed: ${files.join(", ")}`,
            attrs: { "data-testid": "worktree-changed-files" },
          }),
        );
        panel.appendChild(
          el("pre", {
            className: "bs-diff-box",
            text: this.diffData.unified_diff || "(empty diff)",
            attrs: { "data-testid": "worktree-diff" },
          }),
        );
      }
    }

    if (this.pendingConfirm) {
      panel.appendChild(this.renderConfirm(this.pendingConfirm));
    }
    if (this.actionResult) {
      panel.appendChild(
        el("div", {
          className: "bs-badge bs-action-result",
          text: this.actionResult.text,
          attrs: {
            role: "status",
            "data-testid": "action-result",
            "data-action-result": this.actionResult.action,
            "data-ok": String(this.actionResult.ok),
            ...(this.mergeResult ? { "data-outcome": this.mergeResult.outcome } : {}),
          },
        }),
      );
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }

    this.bodyEl.appendChild(panel);
  }
}
