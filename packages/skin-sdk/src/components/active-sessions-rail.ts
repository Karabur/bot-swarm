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

/** `<bs-active-sessions-rail>` — live parallel `task` & `automation` rail with 1-click inline controls. */
export class BsActiveSessionsRail extends BsElement {
  static readonly tagName = "bs-active-sessions-rail";

  private _projectId?: ProjectId;
  private _botId?: BotId;
  private _kindFilter?: SessionKind;
  private _selectedSessionId?: SessionId;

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

  private isRunning(s: WorldSession): boolean {
    return (
      s.state === "queued" ||
      s.state === "thinking" ||
      s.state === "acting" ||
      s.state === "waiting_input"
    );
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

    const panel = el("div", { className: "bs-panel bs-rail" });
    panel.appendChild(
      el("div", { className: "bs-rail-head" }, [
        el("h3", { className: "bs-rail-title", text: "Background Tasks" }),
        el("span", { className: "bs-badge", text: `${sessions.length}` }),
      ]),
    );

    if (sessions.length === 0) {
      panel.appendChild(
        el("div", {
          className: "bs-muted",
          attrs: { style: "padding: 8px 4px;" },
          text: "No background tasks running. Press ⌘Enter in chat to spin one off.",
        }),
      );
    }

    for (const sess of sessions) {
      const quickActions = el("div", { className: "bs-row" });
      if (this.isRunning(sess)) {
        quickActions.appendChild(
          el("span", {
            className: "bs-inline-btn",
            text: "Stop",
            attrs: { role: "button", title: "Cancel task" },
            onClick: (ev) => {
              ev.stopPropagation();
              void this.client.session_cancel({ session_id: sess.id });
            },
          }),
        );
      } else if (sess.state === "completed" && sess.worktree_branch) {
        quickActions.appendChild(
          el("span", {
            className: "bs-inline-btn bs-inline-merge",
            text: "✓ Merge",
            attrs: { role: "button", title: `Merge ${sess.worktree_branch}` },
            onClick: (ev) => {
              ev.stopPropagation();
              void this.client.worktree_merge({ session_id: sess.id });
            },
          }),
        );
      }

      const card = el(
        "button",
        {
          className: "bs-session-card",
          attrs: {
            type: "button",
            "data-session-id": sess.id,
            "data-selected": String(sess.id === this._selectedSessionId),
          },
          onClick: () => {
            this._selectedSessionId = sess.id;
            this.emitEvent("bs-session-select", {
              sessionId: sess.id,
              session: sess,
            });
            this.render();
          },
        },
        [
          el("div", { className: "bs-session-top" }, [
            el("span", { className: "bs-session-title" }, [
              el("span", { className: `bs-dot bs-dot-${sess.state}` }),
              el("span", { text: sess.title }),
            ]),
            quickActions,
          ]),
          el("div", { className: "bs-session-meta" }, [
            el("span", {
              text: `${sess.kind} · ${sess.state.replace(/_/g, " ")}`,
            }),
            sess.worktree_branch
              ? el("span", { text: sess.worktree_branch })
              : null,
          ]),
        ],
      );

      if (typeof sess.progress === "number") {
        const pct = Math.max(0, Math.min(100, Math.round(sess.progress * 100)));
        const fill = el("div", { className: "bs-progress-fill" });
        fill.style.width = `${pct}%`;
        card.appendChild(el("div", { className: "bs-progress-track" }, [fill]));
      }

      panel.appendChild(card);
    }

    this.bodyEl.appendChild(panel);
  }
}
