import { BsElement } from "../base-element.js";
import type { BotId, ProjectId, SessionId, SessionKind } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-session-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  border: 1px solid var(--bs-border, #2c3344);
  background: var(--bs-surface-elevated, #1f2430);
  cursor: pointer;
  width: 100%;
  text-align: left;
  color: inherit;
  font-family: inherit;
}
.bs-session-card[data-selected="true"] {
  border-color: var(--bs-accent, #5b8cff);
}
.bs-progress-track {
  height: 4px;
  border-radius: 999px;
  background: var(--bs-bg, #0f1117);
  overflow: hidden;
}
.bs-progress-fill {
  height: 100%;
  background: var(--bs-accent, #5b8cff);
}
`;

/** `<bs-active-sessions-rail>` — live parallel `task` & `automation` sessions rail. */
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

    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: "Active Sessions" }),
        el("span", { className: "bs-badge", text: `${sessions.length}` }),
      ]),
    );

    if (sessions.length === 0) {
      panel.appendChild(
        el("div", { className: "bs-muted", text: "No background task/automation sessions." }),
      );
    }

    for (const sess of sessions) {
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
            this.emitEvent("bs-session-select", { sessionId: sess.id, session: sess });
            this.render();
          },
        },
        [
          el("div", { className: "bs-row" }, [
            el("span", { className: `bs-dot bs-dot-${sess.state}` }),
            el("strong", { text: sess.title }),
          ]),
          el("div", { className: "bs-row" }, [
            el("span", { className: "bs-badge", text: sess.kind }),
            el("span", { className: "bs-badge", text: sess.state }),
            el("span", { className: "bs-muted", text: sess.activity }),
            sess.worktree_branch
              ? el("span", { className: "bs-badge", text: sess.worktree_branch })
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
