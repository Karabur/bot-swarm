import { BsElement } from "../base-element.js";
import type { BotId, ProjectId } from "../types.js";
import { PROJECT_WORKSPACE_TOPIC, canonicalChannelId } from "../utils/channels.js";
import { clearElement, el } from "../utils/dom.js";
import { icon } from "../utils/icons.js";

const EXTRA_CSS = `
.bs-roster {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.bs-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 6px 8px 4px;
}
.bs-section-label {
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--bs-text-muted, #8b95a7);
}
.bs-nav-item {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 6px;
  border: none;
  background: transparent;
  cursor: pointer;
  width: 100%;
  text-align: left;
  color: var(--bs-text-muted, #8b95a7);
  font-family: inherit;
  transition: background 120ms ease, color 120ms ease;
}
.bs-nav-item:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.04);
  color: var(--bs-text, #eceff4);
}
.bs-nav-item[data-selected="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.08);
  color: var(--bs-text, #eceff4);
}
.bs-nav-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}
.bs-hash {
  width: 14px;
  text-align: center;
  font-weight: 600;
  font-size: 13px;
  color: var(--bs-text-muted, #8b95a7);
  flex-shrink: 0;
}
.bs-bot-meta {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.bs-bot-name {
  font-weight: 500;
  font-size: 13px;
  line-height: 1.25;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bs-bot-sub {
  font-size: 11px;
  color: var(--bs-text-muted, #8b95a7);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bs-nav-right {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}
.bs-count-pill {
  padding: 1px 6px;
  border-radius: 999px;
  font-size: 10.5px;
  font-weight: 600;
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.18);
  color: var(--bs-accent, #5e8bff);
}
.bs-count-pill[data-session-count="0"] {
  display: none;
}
.bs-row-wrap {
  position: relative;
  display: flex;
  align-items: center;
}
.bs-edit-trigger {
  position: absolute;
  right: 6px;
  opacity: 0;
  appearance: none;
  background: var(--bs-surface-elevated, #212633);
  color: var(--bs-text-muted, #8b95a7);
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  border-radius: 5px;
  width: 22px;
  height: 22px;
  font-size: 12px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: opacity 120ms ease, color 120ms ease;
}
.bs-row-wrap:hover .bs-edit-trigger,
.bs-row-wrap:focus-within .bs-edit-trigger,
.bs-edit-trigger:focus-visible {
  opacity: 1;
}
/* Touch screens have no hover: keep the edit control visible. */
@media (hover: none) {
  .bs-edit-trigger { opacity: 1; }
}
.bs-edit-trigger:hover {
  color: var(--bs-text, #eceff4);
}
`;

/** `<bs-bot-roster>` — the Project's group chat and its Bots, one click each. */
export class BsBotRoster extends BsElement {
  static readonly tagName = "bs-bot-roster";

  private _projectId?: ProjectId | null;
  private _selectedBotId?: BotId;
  private _groupActive = false;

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
    if (val) this._groupActive = false;
    this.render();
  }

  get groupActive(): boolean {
    return this._groupActive;
  }

  set groupActive(val: boolean) {
    this._groupActive = val;
    this.render();
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const bots = this.store.getBots(this._projectId);
    const panel = el("div", { className: "bs-panel bs-roster" });

    panel.appendChild(
      el("div", { className: "bs-section-head" }, [
        el("span", { className: "bs-section-label", text: "Group chat" }),
      ]),
    );

    // The Project's group chat: one channel id on every client (review-3 U24).
    panel.appendChild(
      el(
        "button",
        {
          className: "bs-nav-item",
          attrs: {
            type: "button",
            "data-action": "select-group-chat",
            "data-selected": String(this._groupActive),
          },
          onClick: () => {
            this._groupActive = true;
            this.emitEvent("bs-group-select", {
              channelId: canonicalChannelId(PROJECT_WORKSPACE_TOPIC, this._projectId),
            });
            this.render();
          },
        },
        [
          el("div", { className: "bs-nav-left" }, [
            el("span", { className: "bs-hash", text: "#" }),
            el("span", { className: "bs-bot-name", text: PROJECT_WORKSPACE_TOPIC }),
          ]),
        ],
      ),
    );

    panel.appendChild(
      el("div", { className: "bs-section-head" }, [
        el("span", { className: "bs-section-label", text: "Bots" }),
      ]),
    );

    if (bots.length === 0) {
      panel.appendChild(
        el("div", {
          className: "bs-muted",
          attrs: { style: "padding: 4px 8px;" },
          text: "No Bots in this Project yet.",
        }),
      );
    }

    for (const bot of bots) {
      const agg = this.store.getBotAggregateState(bot.id);
      const isSelected = !this._groupActive && bot.id === this._selectedBotId;
      const subtitle =
        bot.activity && bot.activity !== "idle"
          ? bot.activity.replace(/_/g, " ")
          : (bot.role ?? "");

      const wrap = el("div", { className: "bs-row-wrap" });
      const card = el(
        "button",
        {
          className: "bs-nav-item bs-bot-card",
          attrs: {
            type: "button",
            "data-bot-id": bot.id,
            "data-selected": String(isSelected),
          },
          onClick: () => {
            this._groupActive = false;
            this._selectedBotId = bot.id;
            this.emitEvent("bs-bot-select", { botId: bot.id, bot });
            this.render();
          },
        },
        [
          el("div", { className: "bs-nav-left" }, [
            el("span", { className: `bs-dot bs-dot-${agg.state}` }),
            el("div", { className: "bs-bot-meta" }, [
              el("span", { className: "bs-bot-name", text: bot.name }),
              subtitle
                ? el("span", { className: "bs-bot-sub", text: subtitle })
                : null,
            ]),
          ]),
          el("div", { className: "bs-nav-right" }, [
            el("span", {
              className: "bs-count-pill",
              attrs: { "data-session-count": String(agg.activeSessionCount) },
              text: `${agg.activeSessionCount}`,
            }),
          ]),
        ],
      );

      const editBtn = el("button", {
        className: "bs-edit-trigger",
        attrs: {
          type: "button",
          "data-edit-bot": bot.id,
          title: `Edit ${bot.name}`,
          "aria-label": `Edit ${bot.name}`,
        },
        onClick: (ev) => {
          ev.stopPropagation();
          this.emitEvent("bs-bot-edit", { botId: bot.id, bot });
        },
      }, [icon("pencil")]);

      wrap.append(card, editBtn);
      panel.appendChild(wrap);
    }

    this.bodyEl.appendChild(panel);
  }
}
