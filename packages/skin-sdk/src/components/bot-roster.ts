import { BsElement } from "../base-element.js";
import type { BotId, ProjectId } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-bot-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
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
.bs-bot-card[data-selected="true"] {
  border-color: var(--bs-accent, #5b8cff);
}
.bs-bot-meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.bs-bot-name {
  font-weight: 600;
  font-size: 13px;
}
`;

/** `<bs-bot-roster>` — persistent Bots list with status dots and active session counts. */
export class BsBotRoster extends BsElement {
  static readonly tagName = "bs-bot-roster";

  private _projectId?: ProjectId | null;
  private _selectedBotId?: BotId;

  constructor() {
    super(EXTRA_CSS);
  }

  get projectId(): ProjectId | null | undefined {
    return this._projectId;
  }

  set projectId(val: ProjectId | null | undefined) {
    this._projectId = val;
    this.render();
  }

  get selectedBotId(): BotId | undefined {
    return this._selectedBotId;
  }

  set selectedBotId(val: BotId | undefined) {
    this._selectedBotId = val;
    this.render();
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const bots = this.store.getBots(this._projectId);
    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: "Bot Roster" }),
        el("span", { className: "bs-badge", text: `${bots.length} bots` }),
      ]),
    );

    if (bots.length === 0) {
      panel.appendChild(el("div", { className: "bs-muted", text: "No bots registered." }));
    }

    for (const bot of bots) {
      const agg = this.store.getBotAggregateState(bot.id);
      const card = el(
        "button",
        {
          className: "bs-bot-card",
          attrs: {
            type: "button",
            "data-bot-id": bot.id,
            "data-selected": String(bot.id === this._selectedBotId),
          },
          onClick: () => {
            this._selectedBotId = bot.id;
            this.emitEvent("bs-bot-select", { botId: bot.id, bot });
            this.render();
          },
        },
        [
          el("div", { className: "bs-row" }, [
            el("span", { className: `bs-dot bs-dot-${agg.state}` }),
            el("div", { className: "bs-bot-meta" }, [
              el("span", { className: "bs-bot-name", text: bot.name }),
              el("span", {
                className: "bs-muted",
                text: `${bot.role ?? "Agent"} · ${bot.activity}`,
              }),
            ]),
          ]),
          el("div", { className: "bs-row" }, [
            el("span", {
              className: "bs-badge",
              attrs: { "data-session-count": String(agg.activeSessionCount) },
              text: `${agg.activeSessionCount} active`,
            }),
            el("span", { className: "bs-badge", text: agg.state }),
          ]),
        ],
      );
      panel.appendChild(card);
    }

    this.bodyEl.appendChild(panel);
  }
}
