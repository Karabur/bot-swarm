import { BsElement } from "../base-element.js";
import { pendingConfigTrustNotice } from "../ipc.js";
import type { BotId, ContextMountSpec, ProjectId, ProjectManifest, WorldBot } from "../types.js";
import { clearElement, el } from "../utils/dom.js";
import { icon } from "../utils/icons.js";

const EXTRA_CSS = `
.bs-pc-form {
  display: flex;
  flex-direction: column;
  gap: 18px;
}
.bs-pc-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.bs-pc-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--bs-text, #eceff4);
}
.bs-pc-hint {
  font-size: 11.5px;
  color: var(--bs-text-muted, #8b95a7);
  margin: 0;
}
.bs-pc-row {
  display: flex;
  gap: 8px;
  align-items: center;
}
.bs-pc-row > .bs-input {
  flex: 1;
  min-width: 0;
}
.bs-pc-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.bs-pc-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px;
  border-radius: 8px;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.04);
  font-size: 12.5px;
  font-family: var(--bs-font-mono, ui-monospace, monospace);
  overflow-wrap: anywhere;
}
.bs-pc-remove {
  appearance: none;
  border: none;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  cursor: pointer;
  display: inline-flex;
  padding: 2px;
  border-radius: 4px;
}
.bs-pc-remove:hover {
  color: var(--bs-text, #eceff4);
}
.bs-pc-bots {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: 6px;
}
.bs-pc-bot {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  cursor: pointer;
  font-size: 12.5px;
}
.bs-pc-bot:has(input:checked) {
  border-color: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.55);
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.1);
}
.bs-pc-bot-role {
  display: block;
  font-size: 11px;
  color: var(--bs-text-muted, #8b95a7);
}
.bs-pc-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
`;

/** A Project id from its name: `proj_<slug>`. */
export function projectIdFromName(name: string): ProjectId {
  const slug = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "");
  return `proj_${slug || Date.now()}`;
}

/**
 * `<bs-project-create-dialog>` — the "New Project" popup: a name, local folders as context,
 * and the Bots that work in the Project. Saves with `project_save_manifest` and emits
 * `bs-project-created` ({ projectId }) and `bs-dialog-done` (the drawer host closes on it).
 */
export class BsProjectCreateDialog extends BsElement {
  static readonly tagName = "bs-project-create-dialog";

  private name = "";
  private folderDraft = "";
  private folders: string[] = [];
  private selectedBots = new Set<BotId>();
  private botsTouched = false;
  private saving = false;
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  /** True while the form holds input (the drawer host asks before it discards it). */
  hasUnsavedChanges(): boolean {
    return !this.saving && (this.name.trim() !== "" || this.folders.length > 0);
  }

  /** Every Bot on this Node, once each (a Bot can work in many Projects). */
  private allBots(): WorldBot[] {
    const seen = new Map<BotId, WorldBot>();
    for (const bot of this.store.getBots()) {
      if (!seen.has(bot.id)) seen.set(bot.id, bot);
    }
    return [...seen.values()];
  }

  /** Bot ids shown at the last render: a store update renders again only when they change. */
  private shownBots = "";

  protected onStoreUpdate(): void {
    const ids = this.allBots().map((b) => b.id).join(",");
    if (ids !== this.shownBots) this.render();
  }

  private addFolder(): void {
    const path = this.folderDraft.trim();
    if (!path || this.folders.includes(path)) return;
    this.folders = [...this.folders, path];
    this.folderDraft = "";
    this.render();
    this.root.querySelector<HTMLInputElement>('[data-field="project-folder"]')?.focus();
  }

  async create(): Promise<void> {
    const name = this.name.trim();
    if (!name || this.saving) {
      if (!name) {
        this.errorMsg = "Give the Project a name.";
        this.render();
      }
      return;
    }
    // A folder still in the input counts.
    if (this.folderDraft.trim()) this.addFolder();
    const project_id = projectIdFromName(name);
    const context: ContextMountSpec[] = this.folders.map((path) => ({
      kind: "local_dir",
      path,
    }));
    const manifest: ProjectManifest & { bots: BotId[] } = {
      project_id,
      name,
      context,
      bots: [...this.effectiveBots()],
    };
    this.saving = true;
    this.errorMsg = null;
    this.render();
    try {
      const res = await this.client.project_save_manifest({ manifest });
      this.emitEvent("bs-project-created", {
        projectId: res?.project_id ?? project_id,
        notice: res?.pending_config_trust ? pendingConfigTrustNotice(res) : null,
      });
      this.name = "";
      this.folders = [];
      this.emitEvent("bs-dialog-done", {});
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.saving = false;
      this.render();
    }
  }

  /** Until the user picks, every Bot is selected. */
  private effectiveBots(): Set<BotId> {
    return this.botsTouched ? this.selectedBots : new Set(this.allBots().map((b) => b.id));
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const form = el("form", { className: "bs-pc-form", attrs: { novalidate: "" } });
    form.addEventListener("submit", (ev) => {
      ev.preventDefault();
      void this.create();
    });

    // Name
    const nameInput = el("input", {
      className: "bs-input",
      attrs: {
        type: "text",
        placeholder: "e.g. Website relaunch",
        "data-field": "new-project-name",
        "aria-label": "Project name",
        autocomplete: "off",
      },
    });
    nameInput.value = this.name;
    nameInput.addEventListener("input", () => {
      this.name = nameInput.value;
    });
    form.appendChild(
      el("div", { className: "bs-pc-field" }, [
        el("label", { className: "bs-pc-label", text: "Name" }),
        nameInput,
      ]),
    );

    // Context folders
    const folderInput = el("input", {
      className: "bs-input",
      attrs: {
        type: "text",
        placeholder: "~/code/my-repo",
        "data-field": "project-folder",
        "aria-label": "Folder path",
      },
    });
    folderInput.value = this.folderDraft;
    folderInput.addEventListener("input", () => {
      this.folderDraft = folderInput.value;
    });
    folderInput.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter") {
        ev.preventDefault();
        this.addFolder();
      }
    });
    const list = el("div", { className: "bs-pc-list" });
    for (const path of this.folders) {
      list.appendChild(
        el("div", { className: "bs-pc-item", attrs: { "data-folder": path } }, [
          el("span", { text: path }),
          el(
            "button",
            {
              className: "bs-pc-remove",
              attrs: { type: "button", "aria-label": `Remove ${path}`, title: "Remove" },
              onClick: () => {
                this.folders = this.folders.filter((f) => f !== path);
                this.render();
              },
            },
            [icon("x", "")],
          ),
        ]),
      );
    }
    form.appendChild(
      el("div", { className: "bs-pc-field" }, [
        el("label", { className: "bs-pc-label", text: "Context" }),
        el("p", {
          className: "bs-pc-hint",
          text: "Folders the Bots can read and work in. Add SSH, Google Drive or Linear sources later in Context.",
        }),
        list,
        el("div", { className: "bs-pc-row" }, [
          folderInput,
          el(
            "button",
            {
              className: "bs-btn bs-with-icon",
              attrs: { type: "button", "data-action": "add-folder" },
              onClick: () => this.addFolder(),
            },
            [icon("folder-plus"), "Add"],
          ),
        ]),
      ]),
    );

    // Bots
    const bots = this.allBots();
    this.shownBots = bots.map((b) => b.id).join(",");
    const chosen = this.effectiveBots();
    const grid = el("div", { className: "bs-pc-bots" });
    for (const bot of bots) {
      const box = el("input", {
        attrs: { type: "checkbox", "data-bot-id": bot.id },
      });
      box.checked = chosen.has(bot.id);
      box.addEventListener("change", () => {
        if (!this.botsTouched) {
          this.selectedBots = new Set(chosen);
          this.botsTouched = true;
        }
        if (box.checked) this.selectedBots.add(bot.id);
        else this.selectedBots.delete(bot.id);
      });
      grid.appendChild(
        el("label", { className: "bs-pc-bot" }, [
          box,
          el("span", {}, [
            el("span", { text: bot.name }),
            bot.role ? el("span", { className: "bs-pc-bot-role", text: bot.role }) : null,
          ]),
        ]),
      );
    }
    form.appendChild(
      el("div", { className: "bs-pc-field" }, [
        el("span", { className: "bs-pc-label", text: "Bots" }),
        bots.length === 0
          ? el("p", { className: "bs-pc-hint", text: "No Bots yet. You can add them later." })
          : grid,
      ]),
    );

    if (this.errorMsg) {
      form.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }

    form.appendChild(
      el("div", { className: "bs-pc-actions" }, [
        el("button", {
          className: "bs-btn",
          text: "Cancel",
          attrs: { type: "button", "data-action": "cancel-create-project" },
          onClick: () => this.emitEvent("bs-dialog-cancel", {}),
        }),
        el("button", {
          className: "bs-btn bs-btn-primary",
          text: this.saving ? "Creating…" : "Create Project",
          attrs: {
            type: "submit",
            "data-action": "create-project",
            ...(this.saving ? { disabled: "disabled" } : {}),
          },
        }),
      ]),
    );

    this.bodyEl.appendChild(form);
  }
}
