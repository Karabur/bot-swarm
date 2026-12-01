import { escapeHtml, type MobileStore } from "../state.js";
import type {
  RemoteCatalogItem,
  RemoteCatalogWithItems,
  RemoteLaunchParamField,
} from "../types.js";

export interface CatalogSheetDraft {
  loadedKey: string | null;
  loading: boolean;
  loadError: string | null;
  submitError: string | null;
  submitting: boolean;
  catalogs: RemoteCatalogWithItems[];
  selectedCatalogId: string | null;
  selectedItemId: string | null;
  values: Record<string, unknown>;
  contextQueries: Record<string, string>;
  contextResults: Record<string, string[]>;
  activeFocusField: string | null;
}

export function createCatalogSheetDraft(): CatalogSheetDraft {
  return {
    loadedKey: null,
    loading: false,
    loadError: null,
    submitError: null,
    submitting: false,
    catalogs: [],
    selectedCatalogId: null,
    selectedItemId: null,
    values: {},
    contextQueries: {},
    contextResults: {},
    activeFocusField: null,
  };
}

export function resetCatalogSheetDraft(draft: CatalogSheetDraft): void {
  draft.loadedKey = null;
  draft.loading = false;
  draft.loadError = null;
  draft.submitError = null;
  draft.submitting = false;
  draft.catalogs = [];
  draft.selectedCatalogId = null;
  draft.selectedItemId = null;
  draft.values = {};
  draft.contextQueries = {};
  draft.contextResults = {};
  draft.activeFocusField = null;
}

export function mergeLaunchFields(
  catalogSchema: RemoteLaunchParamField[],
  itemInputs: RemoteLaunchParamField[],
): RemoteLaunchParamField[] {
  const byName = new Map<string, RemoteLaunchParamField>();
  for (const field of catalogSchema) {
    byName.set(field.name, field);
  }
  for (const field of itemInputs) {
    byName.set(field.name, field);
  }
  return Array.from(byName.values());
}

function initializeFieldValues(
  fields: RemoteLaunchParamField[],
  store: MobileStore,
  nodeId: string,
  draft: CatalogSheetDraft,
): void {
  const state = store.getState();
  const botsOnNode = state.snapshot.bots.filter((b) => b.node_id === nodeId);
  const projectsOnNode = state.snapshot.projects.filter(
    (p) => p.node_id === nodeId,
  );

  for (const field of fields) {
    if (field.name in draft.values) {
      continue;
    }
    switch (field.kind) {
      case "boolean":
        draft.values[field.name] = Boolean(field.default ?? false);
        break;
      case "number":
        draft.values[field.name] =
          typeof field.default === "number" ? field.default : "";
        break;
      case "file_list":
      case "context_items":
        draft.values[field.name] = Array.isArray(field.default)
          ? field.default.map(String)
          : [];
        break;
      case "bot":
        draft.values[field.name] =
          typeof field.default === "string"
            ? field.default
            : (botsOnNode[0]?.id ?? "");
        break;
      case "project":
        draft.values[field.name] =
          typeof field.default === "string"
            ? field.default
            : (state.selectedProjectId ?? projectsOnNode[0]?.id ?? "");
        break;
      case "select":
        draft.values[field.name] =
          typeof field.default === "string"
            ? field.default
            : (field.options[0] ?? "");
        break;
      case "prompt":
      case "text":
        draft.values[field.name] =
          field.default !== undefined && field.default !== null
            ? String(field.default)
            : "";
        break;
    }
  }
}

export async function loadCatalogsForSheet(
  container: HTMLElement,
  store: MobileStore,
  draft: CatalogSheetDraft,
): Promise<void> {
  const state = store.getState();
  const nodeId = state.selectedNodeId;
  if (!nodeId) {
    return;
  }
  const projectId = state.selectedProjectId;
  const key = `${nodeId}::${projectId ?? ""}`;
  draft.loadedKey = key;
  draft.loading = true;
  draft.loadError = null;
  draft.submitError = null;
  renderCatalogSheet(container, store, draft);

  try {
    const catalogs = await store.rpc.listCatalogs(nodeId, projectId);
    draft.catalogs = catalogs;
    draft.loading = false;
    const firstCatalog = catalogs[0] ?? null;
    draft.selectedCatalogId = firstCatalog?.descriptor.catalog_id ?? null;
    draft.selectedItemId = firstCatalog?.items[0]?.id ?? null;
    draft.values = {};
    draft.contextResults = {};
    draft.contextQueries = {};
    renderCatalogSheet(container, store, draft);
  } catch (err) {
    draft.loading = false;
    draft.loadError = err instanceof Error ? err.message : String(err);
    renderCatalogSheet(container, store, draft);
  }
}

function renderFieldControl(
  field: RemoteLaunchParamField,
  store: MobileStore,
  nodeId: string,
  draft: CatalogSheetDraft,
): string {
  const current = draft.values[field.name];
  const reqMark = field.required ? ` <span style="color:var(--danger)">*</span>` : "";
  const desc = field.description
    ? `<div class="muted" style="font-size:12px;margin-bottom:4px">${escapeHtml(field.description)}</div>`
    : "";

  let controlHtml = "";
  switch (field.kind) {
    case "prompt":
      controlHtml = `
        <textarea
          class="textarea"
          data-field-name="${escapeHtml(field.name)}"
          data-field-kind="prompt"
          placeholder="${escapeHtml(field.label)}"
        >${escapeHtml(typeof current === "string" ? current : "")}</textarea>
      `;
      break;

    case "text":
      controlHtml = `
        <input
          type="text"
          class="input"
          data-field-name="${escapeHtml(field.name)}"
          data-field-kind="text"
          value="${escapeHtml(typeof current === "string" ? current : "")}"
        />
      `;
      break;

    case "number":
      controlHtml = `
        <input
          type="number"
          class="input"
          data-field-name="${escapeHtml(field.name)}"
          data-field-kind="number"
          value="${escapeHtml(current === "" || current === undefined || current === null ? "" : String(current))}"
        />
      `;
      break;

    case "boolean":
      controlHtml = `
        <label class="row" style="font-size:14px">
          <input
            type="checkbox"
            data-field-name="${escapeHtml(field.name)}"
            data-field-kind="boolean"
            ${current ? "checked" : ""}
          />
          <span>${escapeHtml(field.label)}</span>
        </label>
      `;
      break;

    case "select": {
      const optionsHtml = field.options
        .map(
          (opt) =>
            `<option value="${escapeHtml(opt)}" ${current === opt ? "selected" : ""}>${escapeHtml(opt)}</option>`,
        )
        .join("");
      controlHtml = `
        <select class="select" data-field-name="${escapeHtml(field.name)}" data-field-kind="select">
          ${optionsHtml}
        </select>
      `;
      break;
    }

    case "bot": {
      const bots = store
        .getState()
        .snapshot.bots.filter((b) => b.node_id === nodeId);
      const optionsHtml = bots
        .map(
          (bot) =>
            `<option value="${escapeHtml(bot.id)}" ${current === bot.id ? "selected" : ""}>${escapeHtml(bot.name)} (${escapeHtml(bot.id)})</option>`,
        )
        .join("");
      controlHtml = `
        <select class="select" data-field-name="${escapeHtml(field.name)}" data-field-kind="bot">
          ${optionsHtml || `<option value="">No bots available</option>`}
        </select>
      `;
      break;
    }

    case "project": {
      const projects = store
        .getState()
        .snapshot.projects.filter((p) => p.node_id === nodeId);
      const optionsHtml = projects
        .map(
          (proj) =>
            `<option value="${escapeHtml(proj.id)}" ${current === proj.id ? "selected" : ""}>${escapeHtml(proj.name)}</option>`,
        )
        .join("");
      controlHtml = `
        <select class="select" data-field-name="${escapeHtml(field.name)}" data-field-kind="project">
          ${optionsHtml || `<option value="">No projects available</option>`}
        </select>
      `;
      break;
    }

    case "file_list":
    case "context_items": {
      const selected = Array.isArray(current) ? current.map(String) : [];
      const query = draft.contextQueries[field.name] ?? "";
      const results = draft.contextResults[field.name] ?? [];
      const allDisplayed = Array.from(new Set([...selected, ...results]));
      const chipsHtml =
        allDisplayed.length === 0
          ? `<div class="muted" style="font-size:12px">Search project context to attach items.</div>`
          : allDisplayed
              .map((item) => {
                const isSel = selected.includes(item);
                return `<button type="button" class="context-chip ${isSel ? "selected" : ""}" data-action="toggle-context-item" data-field-name="${escapeHtml(field.name)}" data-item-value="${escapeHtml(item)}">${isSel ? "✓ " : "+ "}${escapeHtml(item)}</button>`;
              })
              .join("");

      controlHtml = `
        <div class="stack" data-field-kind="${escapeHtml(field.kind)}" data-field-name="${escapeHtml(field.name)}">
          <div class="row">
            <input
              type="search"
              class="input"
              data-context-search="${escapeHtml(field.name)}"
              placeholder="Search ${field.kind === "file_list" ? "files" : "context items"}…"
              value="${escapeHtml(query)}"
            />
            <button
              type="button"
              class="btn btn-sm"
              data-action="search-context"
              data-field-name="${escapeHtml(field.name)}"
            >
              Search
            </button>
          </div>
          <div class="row-wrap" data-context-chips="${escapeHtml(field.name)}">
            ${chipsHtml}
          </div>
        </div>
      `;
      break;
    }
  }

  return `
    <div data-form-field="${escapeHtml(field.name)}">
      ${field.kind === "boolean" ? "" : `<label class="field-label">${escapeHtml(field.label)}${reqMark}</label>`}
      ${desc}
      ${controlHtml}
    </div>
  `;
}

export function renderCatalogSheet(
  container: HTMLElement,
  store: MobileStore,
  draft: CatalogSheetDraft = createCatalogSheetDraft(),
): void {
  const state = store.getState();
  const nodeId = state.selectedNodeId;
  const projectId = state.selectedProjectId;
  const currentKey = nodeId ? `${nodeId}::${projectId ?? ""}` : null;

  if (nodeId && currentKey && draft.loadedKey !== currentKey && !draft.loading) {
    void loadCatalogsForSheet(container, store, draft);
    return;
  }

  const activeCatalog =
    draft.catalogs.find((c) => c.descriptor.catalog_id === draft.selectedCatalogId) ??
    draft.catalogs[0] ??
    null;

  const activeItem: RemoteCatalogItem | null =
    activeCatalog?.items.find((i) => i.id === draft.selectedItemId) ??
    activeCatalog?.items[0] ??
    null;

  if (activeCatalog && activeItem && nodeId) {
    const mergedFields = mergeLaunchFields(
      activeCatalog.descriptor.launch_schema,
      activeItem.inputs,
    );
    initializeFieldValues(mergedFields, store, nodeId, draft);
  }

  const catalogTabsHtml = draft.catalogs
    .map((cat) => {
      const isAct =
        activeCatalog?.descriptor.catalog_id === cat.descriptor.catalog_id;
      return `
        <button
          type="button"
          class="pill-btn ${isAct ? "active" : ""}"
          data-action="select-catalog"
          data-catalog-id="${escapeHtml(cat.descriptor.catalog_id)}"
        >
          ${escapeHtml(cat.descriptor.title)}
        </button>
      `;
    })
    .join("");

  const itemsListHtml = activeCatalog
    ? activeCatalog.items.length === 0
      ? `<div class="muted">No items registered in ${escapeHtml(activeCatalog.descriptor.title)}.</div>`
      : activeCatalog.items
          .map((item) => {
            const isSel = activeItem?.id === item.id;
            return `
              <button
                type="button"
                class="pill-btn ${isSel ? "active" : ""}"
                data-action="select-catalog-item"
                data-item-id="${escapeHtml(item.id)}"
              >
                ${escapeHtml(item.title)}
              </button>
            `;
          })
          .join("")
    : "";

  const fields =
    activeCatalog && activeItem
      ? mergeLaunchFields(
          activeCatalog.descriptor.launch_schema,
          activeItem.inputs,
        )
      : [];

  const formHtml =
    activeCatalog && activeItem && nodeId
      ? `
        <form class="stack" style="margin-top:12px" data-form="launch-catalog-item">
          <div class="card" style="margin-bottom:4px">
            <strong>${escapeHtml(activeItem.title)}</strong>
            ${activeItem.description ? `<div class="muted" style="margin-top:4px">${escapeHtml(activeItem.description)}</div>` : ""}
          </div>
          ${fields.map((f) => renderFieldControl(f, store, nodeId, draft)).join("")}
          <div class="row-between" style="margin-top:6px">
            <button type="button" class="btn" data-action="close-catalog">Cancel</button>
            <button
              type="submit"
              class="btn btn-primary"
              data-action="launch-catalog-item"
              ${draft.submitting ? "disabled" : ""}
            >
              ${draft.submitting ? "Launching…" : `Run ${escapeHtml(activeItem.title)}`}
            </button>
          </div>
        </form>
      `
      : "";

  container.innerHTML = `
    <div class="sheet-backdrop" data-modal="catalog">
      <div class="sheet-panel" role="dialog" aria-label="Run Catalog or Workflow">
        <div class="row-between" style="margin-bottom:10px">
          <div>
            <h2 style="margin:0;font-size:18px">Run Workflow / Catalog</h2>
            <div class="muted">${escapeHtml(nodeId ?? "No node")}${projectId ? ` · ${escapeHtml(projectId)}` : ""}</div>
          </div>
          <button type="button" class="btn btn-sm" data-action="close-catalog">Close</button>
        </div>

        ${draft.loading ? `<div class="card" data-role="catalog-loading">Loading remote catalogs…</div>` : ""}
        ${draft.loadError ? `<div class="error-banner" data-role="catalog-error">${escapeHtml(draft.loadError)}</div>` : ""}
        ${draft.submitError ? `<div class="error-banner" data-role="catalog-submit-error">${escapeHtml(draft.submitError)}</div>` : ""}

        ${
          !draft.loading && draft.catalogs.length === 0
            ? `<div class="card" data-role="catalog-empty"><p class="muted" style="margin:0">No catalogs available on this node.</p></div>`
            : `
              <div class="channel-tabs" data-role="catalog-tabs">${catalogTabsHtml}</div>
              <div class="row-wrap" data-role="catalog-items">${itemsListHtml}</div>
              ${formHtml}
            `
        }
      </div>
    </div>
  `;

  if (draft.activeFocusField) {
    const focusEl = container.querySelector<HTMLInputElement>(
      `[data-context-search="${CSS.escape(draft.activeFocusField)}"]`,
    );
    if (focusEl) {
      focusEl.focus();
      const len = focusEl.value.length;
      focusEl.setSelectionRange(len, len);
    }
  }

  container
    .querySelectorAll('[data-action="close-catalog"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        resetCatalogSheetDraft(draft);
        store.openModal(null);
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="select-catalog"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const catId = btn.dataset.catalogId ?? null;
        if (!catId) {
          return;
        }
        draft.selectedCatalogId = catId;
        const cat = draft.catalogs.find(
          (c) => c.descriptor.catalog_id === catId,
        );
        draft.selectedItemId = cat?.items[0]?.id ?? null;
        draft.values = {};
        draft.submitError = null;
        renderCatalogSheet(container, store, draft);
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="select-catalog-item"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const itemId = btn.dataset.itemId ?? null;
        if (!itemId) {
          return;
        }
        draft.selectedItemId = itemId;
        draft.values = {};
        draft.submitError = null;
        renderCatalogSheet(container, store, draft);
      });
    });

  // Bind primitive field inputs
  container
    .querySelectorAll<HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>(
      "[data-field-name][data-field-kind]",
    )
    .forEach((el) => {
      const name = el.dataset.fieldName;
      const kind = el.dataset.fieldKind;
      if (!name || !kind || kind === "file_list" || kind === "context_items") {
        return;
      }
      const eventName =
        kind === "boolean" || kind === "select" || kind === "bot" || kind === "project"
          ? "change"
          : "input";
      el.addEventListener(eventName, () => {
        if (kind === "boolean" && el instanceof HTMLInputElement) {
          draft.values[name] = el.checked;
        } else if (kind === "number" && el instanceof HTMLInputElement) {
          draft.values[name] = el.value === "" ? "" : Number(el.value);
        } else {
          draft.values[name] = (el as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement).value;
        }
      });
    });

  const runContextSearch = async (fieldName: string): Promise<void> => {
    if (!nodeId) {
      return;
    }
    const targetProject =
      (typeof draft.values["project_id"] === "string" && draft.values["project_id"]) ||
      projectId ||
      store.getProjectsForNode(nodeId)[0]?.id ||
      "";
    const query = draft.contextQueries[fieldName] ?? "";
    const results = await store.rpc.searchProjectContext(
      nodeId,
      targetProject,
      query,
      20,
    );
    draft.contextResults[fieldName] = results;
    renderCatalogSheet(container, store, draft);
  };

  container
    .querySelectorAll<HTMLInputElement>("[data-context-search]")
    .forEach((input) => {
      input.addEventListener("input", () => {
        const fieldName = input.dataset.contextSearch;
        if (!fieldName) {
          return;
        }
        draft.contextQueries[fieldName] = input.value;
        draft.activeFocusField = fieldName;
        void runContextSearch(fieldName);
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="search-context"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const fieldName = btn.dataset.fieldName;
        if (fieldName) {
          draft.activeFocusField = fieldName;
          void runContextSearch(fieldName);
        }
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="toggle-context-item"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const fieldName = btn.dataset.fieldName;
        const val = btn.dataset.itemValue;
        if (!fieldName || val === undefined) {
          return;
        }
        const current = Array.isArray(draft.values[fieldName])
          ? (draft.values[fieldName] as string[]).slice()
          : [];
        const idx = current.indexOf(val);
        if (idx === -1) {
          current.push(val);
        } else {
          current.splice(idx, 1);
        }
        draft.values[fieldName] = current;
        draft.activeFocusField = null;
        renderCatalogSheet(container, store, draft);
      });
    });

  container
    .querySelector('[data-form="launch-catalog-item"]')
    ?.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (!nodeId || !activeCatalog || !activeItem) {
        return;
      }

      const params: Record<string, unknown> = {};
      for (const field of fields) {
        const val = draft.values[field.name];
        if (field.kind === "number") {
          if (val === "" || val === undefined || val === null) {
            if (field.required) {
              draft.submitError = `Field "${field.label}" is required.`;
              renderCatalogSheet(container, store, draft);
              return;
            }
            continue;
          }
          const num = typeof val === "number" ? val : Number(val);
          if (!Number.isFinite(num)) {
            draft.submitError = `Field "${field.label}" must be a valid number.`;
            renderCatalogSheet(container, store, draft);
            return;
          }
          params[field.name] = num;
        } else if (field.kind === "boolean") {
          params[field.name] = Boolean(val);
        } else if (field.kind === "file_list" || field.kind === "context_items") {
          const arr = Array.isArray(val) ? val.map(String) : [];
          if (field.required && arr.length === 0) {
            draft.submitError = `Select at least one item for "${field.label}".`;
            renderCatalogSheet(container, store, draft);
            return;
          }
          params[field.name] = arr;
        } else {
          const str = typeof val === "string" ? val : "";
          if (field.required && !str.trim()) {
            draft.submitError = `Field "${field.label}" is required.`;
            renderCatalogSheet(container, store, draft);
            return;
          }
          params[field.name] = str;
        }
      }

      const botField = fields.find((f) => f.kind === "bot");
      const botIdFromField =
        botField && typeof params[botField.name] === "string" && params[botField.name]
          ? String(params[botField.name])
          : null;
      const projectField = fields.find((f) => f.kind === "project");
      const projectIdFromField =
        projectField &&
        typeof params[projectField.name] === "string" &&
        params[projectField.name]
          ? String(params[projectField.name])
          : null;

      draft.submitting = true;
      draft.submitError = null;
      renderCatalogSheet(container, store, draft);

      try {
        await store.launchCatalogItem({
          nodeId,
          catalogId: activeCatalog.descriptor.catalog_id,
          itemId: activeItem.id,
          projectId: projectIdFromField ?? projectId,
          botId:
            botIdFromField ??
            store.getBotsForScope(nodeId, projectId)[0]?.id ??
            null,
          params,
        });
        resetCatalogSheetDraft(draft);
      } catch (err) {
        draft.submitting = false;
        draft.submitError = err instanceof Error ? err.message : String(err);
        renderCatalogSheet(container, store, draft);
      }
    });
}
