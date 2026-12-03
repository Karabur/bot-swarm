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
import { replaceTriggersInToml } from "../utils/toml.js";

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
.bs-dirty-guard {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  align-items: center;
  padding: 8px;
  border: 1px solid var(--bs-warning, #f5a623);
  border-radius: 6px;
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
  /** Unsaved edits since the last load or save. */
  private dirty = false;
  /** `bot.toml` was typed into by hand, so the trigger list may no longer match it. */
  private tomlHandEdited = false;
  /** A Bot switch waiting for the user to save or discard unsaved edits. */
  private pendingBotId: BotId | null = null;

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

  /**
   * Switching to another Bot with unsaved edits does not drop them: the editor asks first
   * (Save / Discard / Keep editing) and switches after the answer (review-3 U12).
   */
  set botId(val: BotId) {
    if (this._botId === val) {
      this.pendingBotId = null;
      return;
    }
    if (this.dirty) {
      this.pendingBotId = val;
      this.render();
      return;
    }
    this.switchTo(val);
  }

  /** True while edits have not been saved. */
  get isDirty(): boolean {
    return this.dirty;
  }

  /** Used by `<bs-drawer-host>` before it closes or replaces this editor. */
  hasUnsavedChanges(): boolean {
    return this.dirty;
  }

  private switchTo(val: BotId): void {
    this._botId = val;
    this.pendingBotId = null;
    this.dirty = false;
    this.tomlHandEdited = false;
    this.statusMsg = null;
    if (val && this.isConnected) {
      void this.loadWorkspace();
    } else {
      this.render();
    }
  }

  private markDirty(): void {
    if (this.dirty) return;
    this.dirty = true;
    this.statusMsg = null;
    this.emitEvent("bs-workspace-dirty", { botId: this._botId });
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
    this.dirty = false;
    this.tomlHandEdited = false;
    this.render();
  }

  /** Trigger list changed: write it back into `bot.toml` so the file is what is shown. */
  private setTriggers(next: TriggerSpec[]): void {
    this.triggers = next;
    this.botToml = replaceTriggersInToml(this.botToml, next);
    this.markDirty();
    this.render();
  }

  async saveWorkspace(): Promise<boolean> {
    if (!this._botId) return false;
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
      this.dirty = false;
      this.emitEvent("bs-workspace-saved", { botId: this._botId });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      return false;
    } finally {
      this.saving = false;
      this.render();
    }
    if (this.pendingBotId !== null) {
      this.switchTo(this.pendingBotId);
    } else if (this.tomlHandEdited) {
      // The host parsed the hand-edited file: reload so the trigger list matches it.
      await this.loadWorkspace();
    }
    return true;
  }

  private appendTrigger(spec: TriggerSpec): void {
    this.setTriggers([...this.triggers, spec]);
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

    if (this.pendingBotId !== null) {
      const target = this.pendingBotId;
      panel.appendChild(
        el(
          "div",
          {
            className: "bs-dirty-guard",
            attrs: { role: "alertdialog", "data-testid": "dirty-guard" },
          },
          [
            el("span", {
              text: `Unsaved changes to ${this._botId}. Save them before opening ${target}?`,
            }),
            el("button", {
              className: "bs-btn bs-btn-primary",
              text: "Save",
              attrs: { type: "button", "data-action": "guard-save" },
              onClick: () => void this.saveWorkspace(),
            }),
            el("button", {
              className: "bs-btn",
              text: "Discard",
              attrs: { type: "button", "data-action": "guard-discard" },
              onClick: () => this.switchTo(target),
            }),
            el("button", {
              className: "bs-btn",
              text: "Keep editing",
              attrs: { type: "button", "data-action": "guard-keep" },
              onClick: () => {
                this.pendingBotId = null;
                this.render();
              },
            }),
          ],
        ),
      );
    }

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
        else {
          this.botToml = ta.value;
          this.tomlHandEdited = true;
        }
        this.markDirty();
      });
      panel.appendChild(ta);
    } else if (this.activeTab === "triggers") {
      // After a hand edit of bot.toml this list may be stale; rewriting the file from it would
      // undo the edit. Save first: the host parses the file and the list reloads.
      const locked = this.tomlHandEdited;
      if (locked) {
        panel.appendChild(
          el("div", {
            className: "bs-muted",
            attrs: { "data-testid": "triggers-locked" },
            text: "bot.toml was edited by hand. Save the workspace to refresh this list before adding or removing triggers.",
          }),
        );
      }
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
              attrs: {
                type: "button",
                "data-remove-trigger": String(i),
                ...(locked ? { disabled: "true" } : {}),
              },
              onClick: () => {
                if (this.tomlHandEdited) return;
                this.setTriggers(this.triggers.filter((_, idx) => idx !== i));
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
          attrs: {
            type: "button",
            "data-action": "add-trigger",
            ...(locked ? { disabled: "true" } : {}),
          },
          onClick: () => {
            if (this.tomlHandEdited) return;
            const prompt = this.triggerPrompt.trim() || "Run scheduled check.";
            if (this.triggerKind === "timer") {
              this.appendTrigger({
                kind: "timer",
                cron: this.triggerPrimary.trim(),
                action: { session_prompt: prompt },
              });
            } else if (this.triggerKind === "environment") {
              this.appendTrigger({
                kind: "environment",
                event: (this.triggerPrimary.trim() || "screen.unlocked") as "screen.unlocked",
                action: { session_prompt: prompt },
              });
            } else {
              this.appendTrigger({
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
