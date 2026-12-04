import { BsElement } from "../base-element.js";
import type { BotId, ProjectId, SessionId, SessionKind, WorldSession } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
:host {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.bs-rail {
  display: flex;
  flex-direction: column;
  gap: 6px;
  height: 100%;
  min-height: 0;
  overflow-y: auto;
}
.bs-rail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 2px 4px 6px;
}
.bs-rail-title {
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--bs-text-muted, #8b95a7);
  margin: 0;
}
.bs-session-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 10px;
  border-radius: 8px;
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.07));
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.03);
  cursor: pointer;
  width: 100%;
  text-align: left;
  color: inherit;
  font-family: inherit;
  transition: background 120ms ease, border-color 120ms ease;
}
.bs-session-select {
  appearance: none;
  background: none;
  border: 0;
  padding: 0;
  margin: 0;
  color: inherit;
  font: inherit;
  text-align: left;
  cursor: pointer;
  min-width: 0;
  flex: 1;
}
.bs-session-select:focus-visible,
.bs-inline-btn:focus-visible {
  outline: 2px solid var(--bs-accent, #5e8bff);
  outline-offset: 2px;
}
.bs-inline-btn[disabled] { opacity: 0.6; cursor: default; }
.bs-inline-btn[data-confirming="true"] {
  border-color: var(--bs-danger, #ff6b6b);
  color: var(--bs-danger, #ff6b6b);
}
.bs-rail-result { font-size: 11px; color: var(--bs-text-muted, #8b95a7); }
.bs-rail-result[data-ok="false"] { color: var(--bs-danger, #ff6b6b); }
.bs-session-card:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.055);
}
.bs-session-card[data-selected="true"] {
  border-color: var(--bs-accent, #5e8bff);
}
.bs-session-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.bs-session-title {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
  font-weight: 500;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bs-session-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11px;
  color: var(--bs-text-muted, #8b95a7);
}
.bs-inline-btn {
  appearance: none;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.06);
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  color: var(--bs-text-muted, #8b95a7);
  border-radius: 5px;
  padding: 2px 7px;
  font-size: 10.5px;
  font-family: inherit;
  cursor: pointer;
}
.bs-inline-btn:hover {
  color: var(--bs-text, #eceff4);
}
.bs-inline-merge {
  background: rgba(var(--bs-success-rgb, 62, 207, 142), 0.16);
  border-color: rgba(var(--bs-success-rgb, 62, 207, 142), 0.35);
  color: var(--bs-success, #3ecf8e);
}
.bs-rail-done {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 4px;
}
.bs-rail-done-toggle {
  appearance: none;
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 7px 10px;
  border-radius: 8px;
  border: 0;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  font: inherit;
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}
.bs-rail-done-toggle:hover {
  color: var(--bs-text, #eceff4);
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.04);
}
.bs-rail-done-toggle:focus-visible {
  outline: 2px solid var(--bs-accent, #5e8bff);
  outline-offset: 2px;
}
.bs-rail-done-chevron {
  display: inline-block;
  width: 10px;
  transition: transform 120ms ease;
}
.bs-rail-done-toggle[aria-expanded="true"] .bs-rail-done-chevron {
  transform: rotate(90deg);
}
.bs-rail-done-label { flex: 1; }
.bs-rail-done-failed { color: var(--bs-danger, #ff6b6b); }
.bs-progress-track {
  height: 3px;
  border-radius: 999px;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.07);
  overflow: hidden;
}
.bs-progress-fill {
  height: 100%;
  background: var(--bs-accent, #5e8bff);
}
`;

type RailAction = "stop" | "merge";

/** Per-session state of an inline Stop / Merge action. */
interface RailActionState {
  /** First click arms the action; the second click runs it. */
  confirming?: RailAction;
  busy?: RailAction;
  result?: { ok: boolean; text: string };
}

/** `<bs-active-sessions-rail>` — live parallel `task` & `automation` rail with inline Stop / Merge (two clicks each). */
export class BsActiveSessionsRail extends BsElement {
  static readonly tagName = "bs-active-sessions-rail";

  private _projectId?: ProjectId;
  private _botId?: BotId;
  private _kindFilter?: SessionKind;
  private _selectedSessionId?: SessionId;
  private readonly actions = new Map<SessionId, RailActionState>();
  /** Finished tasks sit in one collapsed group at the end of the rail. */
  private doneExpanded = false;

  constructor() {
    super(EXTRA_CSS);
  }

  get projectId(): ProjectId | undefined {
    return this._projectId;
  }

  set projectId(val: ProjectId | undefined) {
    this._projectId = val;
    this.render();
  }

  get botId(): BotId | undefined {
    return this._botId;
  }

  set botId(val: BotId | undefined) {
    this._botId = val;
    this.render();
  }

  get kindFilter(): SessionKind | undefined {
    return this._kindFilter;
  }

  set kindFilter(val: SessionKind | undefined) {
    this._kindFilter = val;
    this.render();
  }

  get selectedSessionId(): SessionId | undefined {
    return this._selectedSessionId;
  }

  set selectedSessionId(val: SessionId | undefined) {
    this._selectedSessionId = val;
    this.render();
  }

  private isFinished(s: WorldSession): boolean {
    return s.state === "completed" || s.state === "failed" || s.state === "cancelled";
  }

  private isRunning(s: WorldSession): boolean {
    return (
      s.state === "queued" ||
      s.state === "thinking" ||
      s.state === "acting" ||
      s.state === "waiting_input"
    );
  }

  private actionState(id: SessionId): RailActionState {
    let st = this.actions.get(id);
    if (!st) {
      st = {};
      this.actions.set(id, st);
    }
    return st;
  }

  /** Arms `action` on the first click and runs it on the second. */
  async triggerAction(sess: WorldSession, action: RailAction): Promise<void> {
    const st = this.actionState(sess.id);
    if (st.busy) return;
    if (st.confirming !== action) {
      st.confirming = action;
      st.result = undefined;
      this.render();
      return;
    }
    st.confirming = undefined;
    st.busy = action;
    this.render();
    try {
      if (action === "stop") {
        await this.client.session_cancel({ session_id: sess.id });
        st.result = { ok: true, text: "Stopped." };
      } else {
        const res = await this.client.worktree_merge({ session_id: sess.id, cleanup: true });
        st.result = { ok: res.outcome === "merged", text: res.message };
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      st.result = {
        ok: false,
        text: action === "stop" ? `Stop failed: ${msg}` : `Merge failed: ${msg}`,
      };
    } finally {
      st.busy = undefined;
      this.render();
    }
  }

  private actionButton(
    sess: WorldSession,
    action: RailAction,
    label: string,
    title: string,
    extraClass = "",
  ): HTMLButtonElement {
    const st = this.actionState(sess.id);
    const confirming = st.confirming === action;
    const busy = st.busy === action;
    const attrs: Record<string, string> = {
      type: "button",
      title,
      "aria-label": confirming ? `Confirm: ${title}` : title,
      "data-action": action === "stop" ? "stop-session" : "merge-session",
      "data-confirming": String(confirming),
    };
    if (st.busy) attrs.disabled = "";
    return el("button", {
      className: `bs-inline-btn ${extraClass}`.trim(),
      text: busy ? "…" : confirming ? `Confirm ${label.toLowerCase()}?` : label,
      attrs,
      onClick: (ev) => {
        ev.stopPropagation();
        void this.triggerAction(sess, action);
      },
    });
  }

  protected render(): void {
    clearElement(this.bodyEl);
    let sessions = this.store.getSessions({
      projectId: this._projectId,
      botId: this._botId,
      kind: this._kindFilter,
    });
    if (!this._kindFilter) {
      sessions = sessions.filter((s) => s.kind !== "chat");
    }
    const active = sessions.filter((s) => !this.isFinished(s));
    const finished = sessions.filter((s) => this.isFinished(s));

    const panel = el("div", { className: "bs-panel bs-rail" });
    panel.appendChild(
      el("div", { className: "bs-rail-head" }, [
        el("h3", { className: "bs-rail-title", text: "Background Tasks" }),
        el("span", {
          className: "bs-badge",
          text: `${active.length}`,
          attrs: { title: `${active.length} running` },
        }),
      ]),
    );

    if (active.length === 0) {
      panel.appendChild(
        el("div", {
          className: "bs-muted",
          attrs: { style: "padding: 8px 4px;" },
          text: "No background tasks running. Press ⌘Enter in chat to spin one off.",
        }),
      );
    }

    for (const sess of active) panel.appendChild(this.renderCard(sess));

    if (finished.length > 0) {
      const failed = finished.filter((s) => s.state === "failed").length;
      const group = el("div", { className: "bs-rail-done", attrs: { "data-testid": "rail-done" } });
      group.appendChild(
        el(
          "button",
          {
            className: "bs-rail-done-toggle",
            attrs: {
              type: "button",
              "data-action": "toggle-finished",
              "aria-expanded": String(this.doneExpanded),
            },
            onClick: () => {
              this.doneExpanded = !this.doneExpanded;
              this.render();
            },
          },
          [
            el("span", { className: "bs-rail-done-chevron", text: "›", attrs: { "aria-hidden": "true" } }),
            el("span", { className: "bs-rail-done-label", text: `Completed (${finished.length})` }),
            failed > 0
              ? el("span", { className: "bs-rail-done-failed", text: `${failed} failed` })
              : null,
          ],
        ),
      );
      if (this.doneExpanded) {
        for (const sess of finished) group.appendChild(this.renderCard(sess));
      }
      panel.appendChild(group);
    }

    this.bodyEl.appendChild(panel);
  }

  private renderCard(sess: WorldSession): HTMLElement {
    const quickActions = el("div", { className: "bs-row" });
    if (this.isRunning(sess)) {
      quickActions.appendChild(this.actionButton(sess, "stop", "Stop", "Cancel task"));
    } else if (sess.state === "completed" && sess.worktree_branch) {
      quickActions.appendChild(
        this.actionButton(sess, "merge", "Merge", `Merge ${sess.worktree_branch}`, "bs-inline-merge"),
      );
    }

    const select = (): void => {
      this._selectedSessionId = sess.id;
      this.emitEvent("bs-session-select", {
        sessionId: sess.id,
        session: sess,
      });
      this.render();
    };
    const result = this.actions.get(sess.id)?.result;
    // A div, not a button: the Stop / Merge buttons inside must be real buttons too.
    const card = el(
      "div",
      {
        className: "bs-session-card",
        attrs: {
          "data-session-id": sess.id,
          "data-selected": String(sess.id === this._selectedSessionId),
        },
        onClick: select,
      },
      [
        el("div", { className: "bs-session-top" }, [
          el(
            "button",
            {
              className: "bs-session-select bs-session-title",
              attrs: {
                type: "button",
                "aria-pressed": String(sess.id === this._selectedSessionId),
              },
              onClick: (ev) => {
                ev.stopPropagation();
                select();
              },
            },
            [el("span", { className: `bs-dot bs-dot-${sess.state}` }), el("span", { text: sess.title })],
          ),
          quickActions,
        ]),
        el("div", { className: "bs-session-meta" }, [
          el("span", {
            // In the "Completed" group the state is plain; failed / cancelled still say so.
            text:
              sess.state === "completed"
                ? sess.kind
                : `${sess.kind} · ${sess.state.replace(/_/g, " ")}`,
          }),
          sess.worktree_branch ? el("span", { text: sess.worktree_branch }) : null,
        ]),
        result
          ? el("div", {
              className: "bs-rail-result",
              text: result.text,
              attrs: { role: "status", "data-testid": "rail-result", "data-ok": String(result.ok) },
            })
          : null,
      ],
    );

    if (typeof sess.progress === "number") {
      const pct = Math.max(0, Math.min(100, Math.round(sess.progress * 100)));
      const fill = el("div", { className: "bs-progress-fill" });
      fill.style.width = `${pct}%`;
      card.appendChild(el("div", { className: "bs-progress-track" }, [fill]));
    }
    return card;
  }
}
