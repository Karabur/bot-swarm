import { BsElement } from "../base-element.js";
import type { SettingFieldSchema } from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-setting-row { display: flex; flex-direction: column; gap: 4px; }
`;

/** `<bs-plugin-settings-form>` — renders `[settings]` schema from `manifest.toml` and persists via IPC. */
export class BsPluginSettingsForm extends BsElement {
  static readonly tagName = "bs-plugin-settings-form";

  private _pluginId = "";
  private _schema: Record<string, SettingFieldSchema> = {};
  private _values: Record<string, unknown> = {};
  private loading = false;
  private saving = false;
  private statusMsg: string | null = null;
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get pluginId(): string {
    return this._pluginId;
  }

  set pluginId(val: string) {
    if (this._pluginId === val) return;
    this._pluginId = val;
    if (val && this.isConnected && Object.keys(this._schema).length === 0) {
      void this.loadSettings();
    } else {
      this.render();
    }
  }

  get schema(): Record<string, SettingFieldSchema> {
    return this._schema;
  }

  set schema(val: Record<string, SettingFieldSchema>) {
    this._schema = { ...val };
    this.seedDefaults();
    this.render();
  }

  get values(): Record<string, unknown> {
    return { ...this._values };
  }

  set values(val: Record<string, unknown>) {
    this._values = { ...val };
    this.seedDefaults();
    this.render();
  }

  protected onConnect(): void {
    if (this._pluginId && Object.keys(this._schema).length === 0) {
      void this.loadSettings();
    }
  }

  private seedDefaults(): void {
    for (const [key, field] of Object.entries(this._schema)) {
      if (this._values[key] === undefined) {
        if (field.default !== undefined) {
          this._values[key] = field.default;
        } else if (field.type === "boolean") {
          this._values[key] = false;
        } else if (field.type === "select" && field.options?.length) {
          this._values[key] = field.options[0];
        }
      }
    }
  }

  async loadSettings(): Promise<void> {
    if (!this._pluginId) return;
    this.loading = true;
    this.errorMsg = null;
    this.render();
    try {
      const payload = await this.client.plugin_get_settings({
        plugin_id: this._pluginId,
      });
      this._schema = payload.schema;
      this._values = { ...payload.values };
      this.seedDefaults();
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.loading = false;
      this.render();
    }
  }

  async saveSettings(): Promise<void> {
    if (!this._pluginId) return;
    for (const [key, field] of Object.entries(this._schema)) {
      if (!field.required) continue;
      const v = this._values[key];
      if (v === undefined || v === null || v === "") {
        this.errorMsg = `Required setting "${field.label ?? key}" cannot be empty.`;
        this.render();
        return;
      }
    }

    this.saving = true;
    this.errorMsg = null;
    this.statusMsg = null;
    this.render();
    try {
      await this.client.plugin_save_settings({
        plugin_id: this._pluginId,
        values: { ...this._values },
      });
      this.statusMsg = "Settings saved.";
      this.emitEvent("bs-settings-saved", {
        pluginId: this._pluginId,
        values: { ...this._values },
      });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.saving = false;
      this.render();
    }
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", {
          className: "bs-title",
          text: this._pluginId ? `Settings · ${this._pluginId}` : "Plugin Settings",
        }),
        el("button", {
          className: "bs-btn bs-btn-primary",
          text: this.saving ? "Saving..." : "Save Settings",
          attrs: { type: "button", "data-action": "save-settings" },
          onClick: () => void this.saveSettings(),
        }),
      ]),
    );

    if (this.loading) {
      panel.appendChild(el("div", { className: "bs-muted", text: "Loading settings..." }));
      this.bodyEl.appendChild(panel);
      return;
    }

    const entries = Object.entries(this._schema);
    if (entries.length === 0) {
      panel.appendChild(el("div", { className: "bs-muted", text: "No configurable settings." }));
    }

    for (const [key, field] of entries) {
      const row = el("div", {
        className: "bs-setting-row",
        attrs: { "data-setting-key": key, "data-setting-type": field.type },
      });
      row.appendChild(
        el("label", {
          text: `${field.label ?? key}${field.required ? " *" : ""}`,
        }),
      );
      if (field.description) {
        row.appendChild(el("span", { className: "bs-muted", text: field.description }));
      }

      const val = this._values[key];
      if (field.type === "boolean") {
        const chk = el("input", {
          attrs: { type: "checkbox", "data-setting-input": key },
        });
        chk.checked = Boolean(val);
        chk.addEventListener("change", () => {
          this._values[key] = chk.checked;
        });
        row.appendChild(chk);
      } else if (field.type === "select") {
        const sel = el("select", {
          className: "bs-select",
          attrs: { "data-setting-input": key },
        });
        for (const opt of field.options ?? []) {
          sel.appendChild(el("option", { text: opt, attrs: { value: opt } }));
        }
        sel.value = typeof val === "string" ? val : field.options?.[0] ?? "";
        this._values[key] = sel.value;
        sel.addEventListener("change", () => {
          this._values[key] = sel.value;
        });
        row.appendChild(sel);
      } else if (field.type === "number" || field.type === "integer") {
        const inp = el("input", {
          className: "bs-input",
          attrs: {
            type: "number",
            step: field.type === "integer" ? "1" : "any",
            "data-setting-input": key,
          },
        });
        inp.value = val !== undefined && val !== null ? String(val) : "";
        inp.addEventListener("input", () => {
          if (inp.value === "") {
            this._values[key] = undefined;
          } else {
            const parsed = Number(inp.value);
            this._values[key] =
              field.type === "integer" ? Math.trunc(parsed) : parsed;
          }
        });
        row.appendChild(inp);
      } else {
        const inp = el("input", {
          className: "bs-input",
          attrs: { type: "text", "data-setting-input": key },
        });
        inp.value = typeof val === "string" ? val : "";
        inp.addEventListener("input", () => {
          this._values[key] = inp.value;
        });
        row.appendChild(inp);
      }

      panel.appendChild(row);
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
