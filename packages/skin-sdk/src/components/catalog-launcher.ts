import { BsElement } from "../base-element.js";
import type {
  CatalogItem,
  CatalogListEntry,
  CatalogLoadError,
  LaunchParamField,
  ProjectId,
} from "../types.js";
import { clearElement, el } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-catalog-tabs { display: flex; flex-wrap: wrap; gap: 6px; }
.bs-item-list { display: flex; flex-direction: column; gap: 6px; }
.bs-item-btn {
  text-align: left;
  padding: 8px;
  border-radius: 6px;
  border: 1px solid var(--bs-border, #2c3344);
  background: var(--bs-surface-elevated, #1f2430);
  color: inherit;
  cursor: pointer;
  font-family: inherit;
}
.bs-item-btn[data-active="true"] {
  border-color: var(--bs-accent, #5b8cff);
}
.bs-field { display: flex; flex-direction: column; gap: 4px; }
.bs-field-label { font-size: 12px; font-weight: 500; }
.bs-load-errors {
  border: 1px solid var(--bs-warning, #f5a623);
  border-radius: 6px;
  padding: 8px;
  font-size: 12px;
}
.bs-load-errors ul { margin: 6px 0 0; padding-left: 18px; }
.bs-load-errors code { font-family: var(--bs-font-mono, ui-monospace, monospace); }
`;

/** Normalizes host payloads (`descriptor` vs `catalog`, missing arrays). */
export function normalizeCatalogEntries(raw: unknown): CatalogListEntry[] {
  if (!Array.isArray(raw)) return [];
  const out: CatalogListEntry[] = [];
  for (const entry of raw as Array<Partial<CatalogListEntry>>) {
    const catalog = entry?.catalog ?? entry?.descriptor;
    if (!catalog) continue;
    out.push({
      catalog: { ...catalog, launch_schema: catalog.launch_schema ?? [] },
      items: (entry.items ?? []).map((i) => ({ ...i, inputs: i.inputs ?? [] })),
      load_errors: entry.load_errors ?? [],
    });
  }
  return out;
}

/** Heading for a catalog's load errors, e.g. "2 workflow files could not be loaded". */
export function describeLoadErrors(entry: CatalogListEntry): string {
  const n = entry.load_errors?.length ?? 0;
  if (entry.catalog.catalog_id === "workflows") {
    return `${n} workflow ${n === 1 ? "file" : "files"} could not be loaded`;
  }
  return `${n} ${n === 1 ? "source" : "sources"} in ${entry.catalog.title} could not be loaded`;
}

/** `<bs-catalog-launcher>` — lists Workflows & plugin catalogs and renders `launch_schema` forms. */
export class BsCatalogLauncher extends BsElement {
  static readonly tagName = "bs-catalog-launcher";

  private _projectId?: ProjectId;
  private _catalogs: CatalogListEntry[] = [];
  private selectedCatalogId?: string;
  private selectedItemId?: string;
  private formValues: Record<string, unknown> = {};
  private loading = false;
  private launching = false;
  private launchMessage: string | null = null;
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get projectId(): ProjectId | undefined {
    return this._projectId;
  }

  set projectId(val: ProjectId | undefined) {
    this._projectId = val;
    if (val) {
      this.formValues.project = val;
    }
    if (this.isConnected) {
      void this.loadCatalogs();
    } else {
      this.render();
    }
  }

  get catalogs(): CatalogListEntry[] {
    return this._catalogs;
  }

  set catalogs(val: CatalogListEntry[]) {
    this._catalogs = normalizeCatalogEntries(val);
    this.ensureSelection();
    this.render();
  }

  protected onConnect(): void {
    if (this._catalogs.length === 0) {
      void this.loadCatalogs();
    }
  }

  async loadCatalogs(): Promise<void> {
    this.loading = true;
    this.errorMsg = null;
    this.render();
    try {
      const result = await this.client.catalog_list(
        this._projectId ? { project_id: this._projectId } : undefined,
      );
      this._catalogs = normalizeCatalogEntries(result);
      this.ensureSelection();
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.loading = false;
      this.render();
    }
  }

  selectCatalog(catalogId: string): void {
    this.selectedCatalogId = catalogId;
    const entry = this._catalogs.find((c) => c.catalog.catalog_id === catalogId);
    this.selectedItemId = entry?.items[0]?.id;
    this.resetDefaultsForSelection();
    this.render();
  }

  selectItem(itemId: string): void {
    this.selectedItemId = itemId;
    this.resetDefaultsForSelection();
    this.render();
  }

  private ensureSelection(): void {
    if (!this.selectedCatalogId && this._catalogs.length > 0) {
      this.selectedCatalogId = this._catalogs[0].catalog.catalog_id;
    }
    const entry = this._catalogs.find(
      (c) => c.catalog.catalog_id === this.selectedCatalogId,
    );
    if (entry && !entry.items.some((i) => i.id === this.selectedItemId)) {
      this.selectedItemId = entry.items[0]?.id;
    }
    this.resetDefaultsForSelection();
  }

  private getActiveFields(
    entry: CatalogListEntry,
    item: CatalogItem | undefined,
  ): LaunchParamField[] {
    const byName = new Map<string, LaunchParamField>();
    for (const f of entry.catalog.launch_schema) {
      byName.set(f.name, f);
    }
    if (item) {
      for (const f of item.inputs) {
        byName.set(f.name, f);
      }
    }
    return Array.from(byName.values());
  }

  private resetDefaultsForSelection(): void {
    const entry = this._catalogs.find(
      (c) => c.catalog.catalog_id === this.selectedCatalogId,
    );
    if (!entry) return;
    const item = entry.items.find((i) => i.id === this.selectedItemId);
    const fields = this.getActiveFields(entry, item);
    const next: Record<string, unknown> = {};
    for (const f of fields) {
      if (f.default !== undefined && f.default !== null) {
        next[f.name] = f.default;
      } else if (f.kind === "project" && this._projectId) {
        next[f.name] = this._projectId;
      } else if (f.kind === "project") {
        next[f.name] = this.store.getProjects()[0]?.id ?? "";
      } else if (f.kind === "bot") {
        next[f.name] = this.store.getBots(this._projectId)[0]?.id ?? "";
      } else if (f.kind === "select") {
        next[f.name] = f.options[0] ?? "";
      } else if (f.kind === "boolean") {
        next[f.name] = false;
      } else if (f.kind === "file_list" || f.kind === "context_items") {
        next[f.name] = [];
      } else {
        next[f.name] = "";
      }
    }
    this.formValues = next;
  }

  async launch(): Promise<void> {
    if (!this.selectedCatalogId || !this.selectedItemId) return;
    const entry = this._catalogs.find(
      (c) => c.catalog.catalog_id === this.selectedCatalogId,
    );
    if (!entry) return;
    const item = entry.items.find((i) => i.id === this.selectedItemId);
    const fields = this.getActiveFields(entry, item);

    for (const f of fields) {
      if (!f.required) continue;
      const val = this.formValues[f.name];
      const empty =
        val === undefined ||
        val === null ||
        val === "" ||
        (Array.isArray(val) && val.length === 0);
      if (empty) {
        this.errorMsg = `Required field "${f.label}" cannot be empty.`;
        this.render();
        return;
      }
    }

    this.launching = true;
    this.errorMsg = null;
    this.launchMessage = null;
    this.render();

    try {
      const result = await this.client.catalog_launch({
        catalog_id: this.selectedCatalogId,
        item_id: this.selectedItemId,
        params: { ...this.formValues },
      });
      this.launchMessage = `Launched (${result.status})${result.session_id ? `: ${result.session_id}` : ""}`;
      this.emitEvent("bs-catalog-launched", {
        catalogId: this.selectedCatalogId,
        itemId: this.selectedItemId,
        params: { ...this.formValues },
        result,
      });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.launching = false;
      this.render();
    }
  }

  private renderField(field: LaunchParamField): HTMLElement {
    const wrap = el("div", {
      className: "bs-field",
      attrs: { "data-field-name": field.name, "data-field-kind": field.kind },
    });
    wrap.appendChild(
      el("label", {
        className: "bs-field-label",
        text: `${field.label}${field.required ? " *" : ""}`,
      }),
    );
    if (field.description) {
      wrap.appendChild(el("span", { className: "bs-muted", text: field.description }));
    }

    const current = this.formValues[field.name];

    switch (field.kind) {
      case "prompt": {
        const ta = el("textarea", {
          className: "bs-textarea",
          attrs: { "data-input": field.name },
        });
        ta.value = typeof current === "string" ? current : "";
        ta.addEventListener("input", () => {
          this.formValues[field.name] = ta.value;
        });
        wrap.appendChild(ta);
        break;
      }
      case "file_list":
      case "context_items": {
        const inp = el("input", {
          className: "bs-input",
          attrs: {
            type: "text",
            placeholder: "Comma-separated paths or refs",
            "data-input": field.name,
          },
        });
        inp.value = Array.isArray(current)
          ? current.map(String).join(", ")
          : typeof current === "string"
            ? current
            : "";
        inp.addEventListener("input", () => {
          this.formValues[field.name] = inp.value
            .split(",")
            .map((s) => s.trim())
            .filter(Boolean);
        });
        wrap.appendChild(inp);
        break;
      }
      case "project": {
        const projects = this.store.getProjects();
        const sel = el("select", {
          className: "bs-select",
          attrs: { "data-input": field.name },
        });
        for (const p of projects) {
          sel.appendChild(
            el("option", { text: p.name, attrs: { value: p.id } }),
          );
        }
        sel.value = typeof current === "string" ? current : projects[0]?.id ?? "";
        this.formValues[field.name] = sel.value;
        sel.addEventListener("change", () => {
          this.formValues[field.name] = sel.value;
        });
        wrap.appendChild(sel);
        break;
      }
      case "bot": {
        const bots = this.store.getBots(this._projectId);
        const sel = el("select", {
          className: "bs-select",
          attrs: { "data-input": field.name },
        });
        for (const b of bots) {
          sel.appendChild(
            el("option", { text: b.name, attrs: { value: b.id } }),
          );
        }
        sel.value = typeof current === "string" ? current : bots[0]?.id ?? "";
        this.formValues[field.name] = sel.value;
        sel.addEventListener("change", () => {
          this.formValues[field.name] = sel.value;
        });
        wrap.appendChild(sel);
        break;
      }
      case "select": {
        const sel = el("select", {
          className: "bs-select",
          attrs: { "data-input": field.name },
        });
        for (const opt of field.options) {
          sel.appendChild(el("option", { text: opt, attrs: { value: opt } }));
        }
        sel.value = typeof current === "string" ? current : field.options[0] ?? "";
        this.formValues[field.name] = sel.value;
        sel.addEventListener("change", () => {
          this.formValues[field.name] = sel.value;
        });
        wrap.appendChild(sel);
        break;
      }
      case "boolean": {
        const chk = el("input", {
          attrs: { type: "checkbox", "data-input": field.name },
        });
        chk.checked = Boolean(current);
        chk.addEventListener("change", () => {
          this.formValues[field.name] = chk.checked;
        });
        wrap.appendChild(chk);
        break;
      }
      case "number": {
        const inp = el("input", {
          className: "bs-input",
          attrs: { type: "number", "data-input": field.name },
        });
        inp.value =
          current !== undefined && current !== null ? String(current) : "";
        inp.addEventListener("input", () => {
          this.formValues[field.name] =
            inp.value === "" ? undefined : Number(inp.value);
        });
        wrap.appendChild(inp);
        break;
      }
      case "text":
      default: {
        const inp = el("input", {
          className: "bs-input",
          attrs: { type: "text", "data-input": field.name },
        });
        inp.value = typeof current === "string" ? current : "";
        inp.addEventListener("input", () => {
          this.formValues[field.name] = inp.value;
        });
        wrap.appendChild(inp);
        break;
      }
    }

    return wrap;
  }

  private renderLoadErrors(entry: CatalogListEntry): HTMLElement | null {
    const errors: CatalogLoadError[] = entry.load_errors ?? [];
    if (errors.length === 0) return null;
    const list = el("ul");
    for (const err of errors) {
      list.appendChild(
        el("li", { attrs: { "data-load-error-file": err.file ?? "" } }, [
          err.file ? el("code", { text: err.file }) : null,
          el("span", { text: err.file ? `: ${err.reason}` : err.reason }),
        ]),
      );
    }
    return el(
      "div",
      {
        className: "bs-load-errors",
        attrs: { role: "alert", "data-catalog-errors": entry.catalog.catalog_id },
      },
      [el("strong", { text: describeLoadErrors(entry) }), list],
    );
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: "Catalog & Workflow Launcher" }),
        el("button", {
          className: "bs-btn",
          text: "Refresh",
          attrs: { type: "button", "data-action": "refresh-catalogs" },
          onClick: () => void this.loadCatalogs(),
        }),
      ]),
    );

    if (this.loading) {
      panel.appendChild(el("div", { className: "bs-muted", text: "Loading catalogs..." }));
      this.bodyEl.appendChild(panel);
      return;
    }

    for (const entry of this._catalogs) {
      const errorsEl = this.renderLoadErrors(entry);
      if (errorsEl) panel.appendChild(errorsEl);
    }

    if (this._catalogs.length === 0) {
      panel.appendChild(el("div", { className: "bs-muted", text: "No catalogs registered." }));
      this.bodyEl.appendChild(panel);
      return;
    }

    const tabs = el("div", { className: "bs-catalog-tabs" });
    for (const c of this._catalogs) {
      tabs.appendChild(
        el("button", {
          className: "bs-btn",
          text: c.catalog.title,
          attrs: {
            type: "button",
            "data-catalog-id": c.catalog.catalog_id,
            "data-active": String(c.catalog.catalog_id === this.selectedCatalogId),
          },
          onClick: () => this.selectCatalog(c.catalog.catalog_id),
        }),
      );
    }
    panel.appendChild(tabs);

    const activeEntry = this._catalogs.find(
      (c) => c.catalog.catalog_id === this.selectedCatalogId,
    );
    if (activeEntry) {
      const itemsList = el("div", { className: "bs-item-list" });
      for (const item of activeEntry.items) {
        itemsList.appendChild(
          el(
            "button",
            {
              className: "bs-item-btn",
              attrs: {
                type: "button",
                "data-item-id": item.id,
                "data-active": String(item.id === this.selectedItemId),
              },
              onClick: () => this.selectItem(item.id),
            },
            [
              el("div", { className: "bs-title", text: item.title }),
              item.description
                ? el("div", { className: "bs-muted", text: item.description })
                : null,
            ],
          ),
        );
      }
      panel.appendChild(itemsList);

      const activeItem = activeEntry.items.find(
        (i) => i.id === this.selectedItemId,
      );
      const fields = this.getActiveFields(activeEntry, activeItem);
      for (const f of fields) {
        panel.appendChild(this.renderField(f));
      }

      if (activeItem) {
        panel.appendChild(
          el("button", {
            className: "bs-btn bs-btn-primary",
            text: this.launching ? "Launching..." : `Launch ${activeItem.title}`,
            attrs: { type: "button", "data-action": "launch-catalog-item" },
            onClick: () => void this.launch(),
          }),
        );
      }
    }

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }
    if (this.launchMessage) {
      panel.appendChild(
        el("div", { className: "bs-badge", text: this.launchMessage }),
      );
    }

    this.bodyEl.appendChild(panel);
  }
}
