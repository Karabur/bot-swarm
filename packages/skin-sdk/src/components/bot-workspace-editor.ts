import { BsElement } from "../base-element.js";
import { PENDING_CONFIG_TRUST_NOTICE } from "../ipc.js";
import type {
  BotId,
  BotWorkspaceFiles,
  MemoryEntrySummary,
  ProjectId,
  TriggerSpec,
} from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-tabs { display: flex; gap: 4px; border-bottom: 1px solid var(--bs-border, #2c3344); padding-bottom: 8px; }
.bs-tab[data-active="true"] { border-color: var(--bs-accent, #5b8cff); color: var(--bs-accent, #5b8cff); }
.bs-editor-area { min-height: 180px; }
.bs-trigger-row {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 6px 8px;
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: 6px;
  background: var(--bs-surface-elevated, #1f2430);
}
.bs-memory-item {
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: 6px;
  padding: 8px;
  background: var(--bs-bg, #0f1117);
}
`;

type EditorTab = "soul" | "agents" | "toml" | "triggers" | "memory";

/** `<bs-bot-workspace-editor>` — edit `SOUL.md`, `AGENTS.md`, `bot.toml`, `[[triggers]]`, and view `memory/`. */
export class BsBotWorkspaceEditor extends BsElement {
  static readonly tagName = "bs-bot-workspace-editor";

  private _botId: BotId = "";
  /** Project of the Bot, from the last read (sent back on save). */
  private projectId: ProjectId | null = null;
  private activeTab: EditorTab = "soul";
  private soulMd = "";
  private agentsMd = "";
  private botToml = "";
  private triggers: TriggerSpec[] = [];
  private memoryEntries: MemoryEntrySummary[] = [];
  private loading = false;
  private saving = false;
  private statusMsg: string | null = null;
  private errorMsg: string | null = null;

  // Trigger quick-add draft
  private triggerKind: "timer" | "environment" | "integration" = "timer";
  private triggerPrimary = "0 9 * * 1-5";
  private triggerSecondary = "";
  private triggerPrompt = "";

  constructor() {
    super(EXTRA_CSS);
  }

  get botId(): BotId {
    return this._botId;
  }

  set botId(val: BotId) {
    if (this._botId === val) return;
    this._botId = val;
    if (val && this.isConnected) {
      void this.loadWorkspace();
    } else {
      this.render();
    }
  }

  protected onConnect(): void {
    if (this._botId) {
      void this.loadWorkspace();
    }
  }

  async loadWorkspace(): Promise<void> {
    if (!this._botId) return;
    this.loading = true;
    this.errorMsg = null;
    this.render();
    try {
      const files = await this.client.bot_read_workspace({ bot_id: this._botId });
      this.applyWorkspaceFiles(files);
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.loading = false;
      this.render();
    }
  }

  applyWorkspaceFiles(files: BotWorkspaceFiles): void {
    this._botId = files.bot_id;
    this.projectId = files.project_id ?? null;
    this.soulMd = files.soul_md;
    this.agentsMd = files.agents_md;
    this.botToml = files.bot_toml;
    this.triggers = files.manifest?.triggers ? [...files.manifest.triggers] : [];
    this.memoryEntries = [...(files.recent_memories ?? [])];
    this.render();
  }

  async saveWorkspace(): Promise<void> {
    if (!this._botId) return;
    this.saving = true;
    this.errorMsg = null;
    this.statusMsg = null;
    this.render();
    try {
      const res = await this.client.bot_save_workspace({
        bot_id: this._botId,
        project_id: this.projectId,
        soul_md: this.soulMd,
        agents_md: this.agentsMd,
        bot_toml: this.botToml,
      });
      const hash = res.sha256;
      this.statusMsg = res.pending_config_trust
        ? PENDING_CONFIG_TRUST_NOTICE
        : hash
          ? `Saved & trusted (${hash.slice(0, 12)})`
          : "Workspace saved.";
      this.emitEvent("bs-workspace-saved", { botId: this._botId });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.saving = false;
      this.render();
    }
  }

  private appendTriggerToToml(spec: TriggerSpec): void {
    this.triggers = [...this.triggers, spec];
    const lines: string[] = ["", "[[triggers]]", `kind = "${spec.kind}"`];
    if (spec.kind === "timer" && spec.cron) {
      lines.push(`cron = "${spec.cron}"`);
    } else if (spec.kind === "environment") {
      lines.push(`event = "${spec.event}"`);
    } else if (spec.kind === "integration") {
      lines.push(`connector = "${spec.connector}"`);
      lines.push(`event = "${spec.event}"`);
    }
    if ("session_prompt" in spec.action) {
      const escaped = spec.action.session_prompt.replace(/"/g, '\\"');
      lines.push(`action = { session_prompt = "${escaped}" }`);
    } else {
      lines.push(`action = { workflow = "${spec.action.workflow}" }`);
    }
    this.botToml = `${this.botToml.trimEnd()}\n${lines.join("\n")}\n`;
    this.render();
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", {
          className: "bs-title",
          text: this._botId ? `Bot Workspace · ${this._botId}` : "Bot Workspace Editor",
        }),
        el("button", {
          className: "bs-btn bs-btn-primary",
          text: this.saving ? "Saving..." : "Save Workspace",
          attrs: { type: "button", "data-action": "save-workspace" },
          onClick: () => void this.saveWorkspace(),
        }),
      ]),
    );

    const tabs: Array<{ id: EditorTab; label: string }> = [
      { id: "soul", label: "SOUL.md" },
      { id: "agents", label: "AGENTS.md" },
      { id: "toml", label: "bot.toml" },
      { id: "triggers", label: `Triggers (${this.triggers.length})` },
      { id: "memory", label: `memory/ (${this.memoryEntries.length})` },
    ];
    const tabBar = el("div", { className: "bs-tabs" });
    for (const t of tabs) {
      tabBar.appendChild(
        el("button", {
          className: "bs-btn bs-tab",
          text: t.label,
          attrs: {
            type: "button",
            "data-tab": t.id,
            "data-active": String(this.activeTab === t.id),
          },
          onClick: () => {
            this.activeTab = t.id;
            this.render();
          },
        }),
      );
    }
    panel.appendChild(tabBar);

    if (this.loading) {
      panel.appendChild(el("div", { className: "bs-muted", text: "Loading workspace..." }));
    } else if (this.activeTab === "soul" || this.activeTab === "agents" || this.activeTab === "toml") {
      const ta = el("textarea", {
        className: "bs-textarea bs-editor-area",
        attrs: { "data-editor-tab": this.activeTab },
      });
      ta.value =
        this.activeTab === "soul"
          ? this.soulMd
          : this.activeTab === "agents"
            ? this.agentsMd
            : this.botToml;
      ta.addEventListener("input", () => {
        if (this.activeTab === "soul") this.soulMd = ta.value;
        else if (this.activeTab === "agents") this.agentsMd = ta.value;
        else this.botToml = ta.value;
      });
      panel.appendChild(ta);
    } else if (this.activeTab === "triggers") {
      for (let i = 0; i < this.triggers.length; i++) {
        const tr = this.triggers[i];
        const summary =
          tr.kind === "timer"
            ? `timer · ${tr.cron ?? `every ${tr.interval_sec}s`}`
            : tr.kind === "environment"
              ? `environment · ${tr.event}`
              : `integration · ${tr.connector}:${tr.event}`;
        panel.appendChild(
          el("div", { className: "bs-trigger-row" }, [
            el("span", { text: summary }),
            el("button", {
              className: "bs-btn",
              text: "Remove",
              attrs: { type: "button", "data-remove-trigger": String(i) },
              onClick: () => {
                this.triggers = this.triggers.filter((_, idx) => idx !== i);
                this.render();
              },
            }),
          ]),
        );
      }

      const kindSel = el(
        "select",
        { className: "bs-select", attrs: { "data-field": "trigger-kind" } },
        [
          el("option", { text: "Timer (cron)", attrs: { value: "timer" } }),
          el("option", { text: "Environment Event", attrs: { value: "environment" } }),
          el("option", { text: "Integration Webhook/Socket", attrs: { value: "integration" } }),
        ],
      );
      kindSel.value = this.triggerKind;
      kindSel.addEventListener("change", () => {
        this.triggerKind = kindSel.value as "timer" | "environment" | "integration";
        this.triggerPrimary =
          this.triggerKind === "timer"
            ? "0 9 * * 1-5"
            : this.triggerKind === "environment"
              ? "screen.unlocked"
              : "github";
        this.triggerSecondary = this.triggerKind === "integration" ? "pull_request.merged" : "";
        this.render();
      });

      const primaryInput = el("input", {
        className: "bs-input",
        attrs: {
          type: "text",
          placeholder:
            this.triggerKind === "timer"
              ? "Cron expression"
              : this.triggerKind === "environment"
                ? "Event (screen.unlocked)"
                : "Connector (github)",
          "data-field": "trigger-primary",
        },
      });
      primaryInput.value = this.triggerPrimary;
      primaryInput.addEventListener("input", () => {
        this.triggerPrimary = primaryInput.value;
      });

      const promptInput = el("input", {
        className: "bs-input",
        attrs: {
          type: "text",
          placeholder: "Session prompt when triggered",
          "data-field": "trigger-prompt",
        },
      });
      promptInput.value = this.triggerPrompt;
      promptInput.addEventListener("input", () => {
        this.triggerPrompt = promptInput.value;
      });

      panel.appendChild(kindSel);
      panel.appendChild(primaryInput);
      if (this.triggerKind === "integration") {
        const secInput = el("input", {
          className: "bs-input",
          attrs: { type: "text", placeholder: "Event (e.g. pull_request.merged)" },
        });
        secInput.value = this.triggerSecondary;
        secInput.addEventListener("input", () => {
          this.triggerSecondary = secInput.value;
        });
        panel.appendChild(secInput);
      }
      panel.appendChild(promptInput);
      panel.appendChild(
        el("button", {
          className: "bs-btn",
          text: "+ Add Trigger",
          attrs: { type: "button", "data-action": "add-trigger" },
          onClick: () => {
            const prompt = this.triggerPrompt.trim() || "Run scheduled check.";
            if (this.triggerKind === "timer") {
              this.appendTriggerToToml({
                kind: "timer",
                cron: this.triggerPrimary.trim(),
                action: { session_prompt: prompt },
              });
            } else if (this.triggerKind === "environment") {
              this.appendTriggerToToml({
                kind: "environment",
                event: (this.triggerPrimary.trim() || "screen.unlocked") as "screen.unlocked",
                action: { session_prompt: prompt },
              });
            } else {
              this.appendTriggerToToml({
                kind: "integration",
                connector: this.triggerPrimary.trim() || "github",
                event: this.triggerSecondary.trim() || "pull_request.merged",
                action: { session_prompt: prompt },
              });
            }
          },
        }),
      );
    } else if (this.activeTab === "memory") {
      if (this.memoryEntries.length === 0) {
        panel.appendChild(el("div", { className: "bs-muted", text: "No memory files yet." }));
      }
      for (const entry of this.memoryEntries) {
        panel.appendChild(
          el("div", { className: "bs-memory-item" }, [
            el("div", { className: "bs-title", text: entry.file_name }),
            el("pre", { className: "bs-md-pre", text: entry.content }),
          ]),
        );
      }
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }
    if (this.statusMsg) {
      panel.appendChild(el("div", { className: "bs-muted", text: this.statusMsg }));
    }
    this.bodyEl.appendChild(panel);
  }
}
