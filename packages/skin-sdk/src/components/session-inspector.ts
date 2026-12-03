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

/** `<bs-session-inspector>` — session details, subagent tree, Steer/Cancel, DAG, and Worktree Diff & Merge. */
export class BsSessionInspector extends BsElement {
  static readonly tagName = "bs-session-inspector";

  private _sessionId?: SessionId;
  private steerDraft = "";
  private diffData: WorktreeDiffResponse | null = null;
  private mergeResult: WorktreeMergeResponse | null = null;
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

  private async handleCancel(): Promise<void> {
    if (!this._sessionId) return;
    this.busy = true;
    this.errorMsg = null;
    try {
      await this.client.session_cancel({ session_id: this._sessionId });
      this.emitEvent("bs-session-cancelled", { sessionId: this._sessionId });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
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

  private async handleMerge(discard = false): Promise<void> {
    if (!this._sessionId) return;
    this.busy = true;
    this.errorMsg = null;
    try {
      this.mergeResult = await this.client.worktree_merge({
        session_id: this._sessionId,
        discard,
      });
      this.emitEvent("bs-worktree-merged", {
        sessionId: this._sessionId,
        result: this.mergeResult,
      });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.busy = false;
      this.render();
    }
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
            attrs: { type: "button", "data-action": "cancel-session" },
            onClick: () => void this.handleCancel(),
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
            text: "Merge Worktree",
            attrs: { type: "button", "data-action": "merge-worktree" },
            onClick: () => void this.handleMerge(false),
          }),
          el("button", {
            className: "bs-btn",
            text: "Discard",
            attrs: { type: "button", "data-action": "discard-worktree" },
            onClick: () => void this.handleMerge(true),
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
      if (this.mergeResult) {
        panel.appendChild(
          el("div", {
            className: "bs-badge",
            text: this.mergeResult.message,
            attrs: {
              "data-testid": "merge-status",
              "data-outcome": this.mergeResult.outcome,
            },
          }),
        );
      }
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }

    this.bodyEl.appendChild(panel);
  }
}
