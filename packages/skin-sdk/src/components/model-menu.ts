import type {
  BotModelOptions,
  ModelChoice,
  ModelProvider,
  ReasoningEffort,
} from "../types.js";
import { clearElement, el, svgEl } from "../utils/dom.js";

/**
 * The model selector of the chat composer: a small indicator (provider, model, reasoning level)
 * and the popover it opens. The popover has a rail of providers, a model search, the provider's
 * models and, below the list, one row with the reasoning levels of the chosen model.
 *
 * `ModelMenu` owns the popover element. The chat pane keeps that element outside the part it
 * builds again on every World update, so the search field keeps its text and its focus while a
 * Bot answers.
 */

/** Short names, for the indicator and the row of levels. */
const EFFORT_LABELS: Record<ReasoningEffort, string> = {
  low: "Low",
  medium: "Med",
  high: "High",
  xhigh: "XHigh",
  max: "Max",
};
/** Full names, for tooltips and screen readers. */
const EFFORT_NAMES: Record<ReasoningEffort, string> = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
};
const ALL_EFFORTS: ReasoningEffort[] = ["low", "medium", "high", "xhigh", "max"];

export function effortLabel(effort: ReasoningEffort): string {
  return EFFORT_LABELS[effort] ?? effort;
}

export function effortName(effort: ReasoningEffort): string {
  return EFFORT_NAMES[effort] ?? effort;
}

/** What the user chose in the popover. `null` means the provider's own default. */
export interface ModelPick {
  provider: string;
  model: string | null;
  effort: ReasoningEffort | null;
}

type IconShape = [tag: "path" | "circle", attrs: Record<string, string | number>];

/** Plain marks, one per provider (not the providers' logos). */
const PROVIDER_ICONS: Record<string, IconShape[]> = {
  claude: [["path", { d: "M12 3v18M3 12h18M5.6 5.6l12.8 12.8M18.4 5.6 5.6 18.4" }]],
  codex: [
    ["path", { d: "M12 3l7.8 4.5v9L12 21l-7.8-4.5v-9z" }],
    ["path", { d: "M9.5 10l2.5 2-2.5 2M13.5 14h2" }],
  ],
  agy: [["path", { d: "M12 3.5 20 20l-8-4.2L4 20z" }]],
  api: [
    ["path", { d: "M8.5 7 4 12l4.5 5M15.5 7l4.5 5-4.5 5" }],
    ["circle", { cx: 12, cy: 12, r: 1 }],
  ],
};

export function providerIcon(providerId: string): SVGSVGElement {
  const key = providerId.startsWith("api:") ? "api" : providerId;
  const shapes = PROVIDER_ICONS[key] ?? PROVIDER_ICONS.api;
  const svg = svgEl(
    "svg",
    { viewBox: "0 0 24 24", "aria-hidden": "true", focusable: "false" },
    shapes.map(([tag, attrs]) => svgEl(tag, attrs)),
  );
  svg.classList.add("bs-model-icon");
  svg.dataset.provider = key;
  return svg;
}

function findProvider(options: BotModelOptions, id: string): ModelProvider | undefined {
  return options.providers.find((p) => p.id === id);
}

function findModel(provider: ModelProvider | undefined, id: string | null | undefined) {
  return id ? provider?.models.find((m) => m.id === id) : undefined;
}

/** The reasoning levels the user can pick for `model` of `provider`. */
function effortsFor(provider: ModelProvider, model: string | null): ReasoningEffort[] {
  if (provider.id.startsWith("api:")) return [];
  const listed = findModel(provider, model);
  // The provider's default model, or a model the user typed: every level, the CLI decides.
  return listed ? listed.efforts : ALL_EFFORTS;
}

/** The texts of the indicator: `Fable 5.2` + `High`, or `Claude default` + nothing. */
export function modelIndicatorParts(options: BotModelOptions): {
  providerId: string;
  model: string;
  effort: string | null;
  title: string;
} {
  const provider = findProvider(options, options.provider);
  const providerLabel = provider?.label ?? options.provider;
  const listed = findModel(provider, options.model);
  let model: string;
  if (!options.model) {
    model = `${providerLabel} default`;
  } else if (listed) {
    // "Claude Fable 5.2" on the Claude provider reads "Fable 5.2".
    const prefix = `${providerLabel} `;
    model = listed.label.startsWith(prefix) ? listed.label.slice(prefix.length) : listed.label;
  } else {
    model = options.model;
  }
  const effort = options.effort ? effortLabel(options.effort) : null;
  const full = options.model ? (listed?.label ?? options.model) : `${providerLabel} default`;
  const effortText = options.effort ? `, effort ${effortName(options.effort).toLowerCase()}` : "";
  return {
    providerId: options.provider,
    model,
    effort,
    title: `Model: ${full}${effortText}. Click to change.`,
  };
}

export const MODEL_MENU_CSS = `
.bs-model-icon {
  width: 14px;
  height: 14px;
  flex: none;
  fill: none;
  stroke: currentColor;
  stroke-width: 2;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.bs-model-icon[data-provider="claude"] { color: var(--bs-provider-claude, #d97757); }
.bs-model-icon[data-provider="agy"] { color: var(--bs-provider-agy, #6b9bff); }
.bs-model-indicator {
  appearance: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 240px;
  height: 28px;
  padding: 0 8px;
  border: 1px solid transparent;
  border-radius: 7px;
  background: transparent;
  color: var(--bs-text, #eceff4);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
  transition: background 120ms ease, border-color 120ms ease;
}
.bs-model-indicator:hover,
.bs-model-indicator[aria-expanded="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.06);
  border-color: var(--bs-border, rgba(255, 255, 255, 0.08));
}
.bs-model-indicator-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 500;
}
.bs-model-indicator-effort {
  color: var(--bs-text-muted, #8b95a7);
  white-space: nowrap;
}
.bs-model-menu {
  position: absolute;
  z-index: 20;
  right: 8px;
  bottom: 8px;
  width: 440px;
  max-width: calc(100% - 16px);
  /* One height for every provider, so the popover does not jump between them. */
  height: 300px;
  max-height: calc(100% - 16px);
  display: flex;
  overflow: hidden;
  border: 1px solid var(--bs-border-strong, rgba(255, 255, 255, 0.14));
  border-radius: 12px;
  background: var(--bs-surface-elevated, #212633);
  box-shadow: 0 14px 40px rgba(0, 0, 0, 0.45);
  font-size: 12.5px;
}
.bs-model-menu[hidden],
.bs-model-efforts[hidden],
.bs-model-note[hidden] { display: none; }
.bs-model-rail {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 8px 6px;
  border-right: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  background: rgba(0, 0, 0, 0.12);
}
.bs-model-rail-btn {
  appearance: none;
  width: 30px;
  height: 30px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid transparent;
  border-radius: 8px;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  cursor: pointer;
}
.bs-model-rail-btn .bs-model-icon { width: 16px; height: 16px; }
.bs-model-rail-btn:hover { background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.06); }
.bs-model-rail-btn[aria-pressed="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.09);
  border-color: var(--bs-border-strong, rgba(255, 255, 255, 0.14));
  color: var(--bs-text, #eceff4);
}
.bs-model-rail-btn[data-installed="false"] { opacity: 0.45; }
.bs-model-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.bs-model-search {
  flex: none;
  margin: 8px 8px 4px;
  height: 28px;
  padding: 0 9px;
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  border-radius: 7px;
  background: rgba(0, 0, 0, 0.18);
  color: var(--bs-text, #eceff4);
  font-family: inherit;
  font-size: 12.5px;
  outline: none;
}
.bs-model-search:focus { border-color: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.6); }
.bs-model-search::placeholder { color: var(--bs-text-muted, #8b95a7); }
.bs-model-list {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
  padding: 4px 6px 8px;
  overflow-y: auto;
}
.bs-model-empty {
  padding: 6px 8px;
  color: var(--bs-text-muted, #8b95a7);
  font-size: 12px;
}
/* The reasoning levels: one row below the model list. */
.bs-model-efforts {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 8px 7px 14px;
  border-top: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
}
.bs-model-efforts-title {
  flex: none;
  color: var(--bs-text-muted, #8b95a7);
  font-size: 12px;
}
.bs-model-effort-row {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 2px;
}
.bs-model-effort {
  appearance: none;
  height: 26px;
  padding: 0 9px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  font-family: inherit;
  font-size: 12.5px;
  font-weight: 500;
  white-space: nowrap;
  cursor: pointer;
}
.bs-model-effort:hover:not(:disabled) { color: var(--bs-text, #eceff4); }
.bs-model-effort[aria-pressed="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.1);
  color: var(--bs-text, #eceff4);
}
.bs-model-effort:disabled { opacity: 0.5; cursor: default; }
.bs-model-row {
  appearance: none;
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-height: 28px;
  padding: 4px 8px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--bs-text, #eceff4);
  font-family: inherit;
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
}
.bs-model-row:hover:not(:disabled),
.bs-model-row[data-active="true"] {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.07);
}
.bs-model-row:disabled { opacity: 0.5; cursor: default; }
.bs-model-row-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bs-model-row[data-muted="true"] .bs-model-row-label { color: var(--bs-text-muted, #8b95a7); }
.bs-model-check {
  flex: none;
  width: 14px;
  color: var(--bs-accent, #5e8bff);
  font-weight: 700;
}
.bs-model-key {
  flex: none;
  color: var(--bs-text-muted, #8b95a7);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}
.bs-model-note {
  flex: none;
  margin: 0 8px 8px;
  padding: 6px 8px;
  border-radius: 7px;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.05);
  color: var(--bs-text-muted, #8b95a7);
  font-size: 11.5px;
  line-height: 1.4;
}
.bs-model-note[data-kind="error"] { color: var(--bs-danger, #f05a5a); }
.bs-model-note[data-kind="warning"] { color: var(--bs-warning, #f5a623); }
`;

export interface ModelMenuHost {
  /** The user chose a model or a reasoning level. The host saves it, then calls `setOptions`. */
  pick(choice: ModelPick): void;
  /** The popover closed (Escape, a click outside, or `close()`). */
  closed(): void;
}

export type ModelMenuNote = { kind: "info" | "warning" | "error"; text: string };

export class ModelMenu {
  /** The popover. The host puts it in its own shadow root and places it. */
  readonly element: HTMLDivElement;
  private options: BotModelOptions | null = null;
  private tab = "";
  private query = "";
  /** Index of the row that Enter picks (the rows the search shows). */
  private active = 0;
  private busy = false;
  private note: ModelMenuNote | null = null;
  private readonly search: HTMLInputElement;
  private readonly rail: HTMLDivElement;
  private readonly list: HTMLDivElement;
  private readonly efforts: HTMLDivElement;
  private readonly noteEl: HTMLDivElement;
  private rows: Array<{ model: string | null }> = [];

  constructor(private readonly host: ModelMenuHost) {
    this.search = el("input", {
      className: "bs-model-search",
      attrs: {
        type: "text",
        placeholder: "Search models…",
        "aria-label": "Search models",
        "data-field": "model-search",
        autocomplete: "off",
        spellcheck: "false",
      },
    });
    this.rail = el("div", {
      className: "bs-model-rail",
      attrs: { role: "group", "aria-label": "Provider" },
    });
    this.list = el("div", {
      className: "bs-model-list",
      attrs: { role: "group", "aria-label": "Model" },
    });
    this.efforts = el("div", {
      className: "bs-model-efforts",
      attrs: { role: "group", "aria-label": "Effort" },
    });
    this.noteEl = el("div", { className: "bs-model-note", attrs: { role: "status" } });
    this.element = el(
      "div",
      {
        className: "bs-model-menu",
        attrs: {
          role: "dialog",
          "aria-label": "Model and reasoning",
          "data-testid": "model-menu",
          hidden: "",
        },
      },
      [
        this.rail,
        el("div", { className: "bs-model-main" }, [
          this.search,
          this.list,
          this.noteEl,
          this.efforts,
        ]),
      ],
    );

    this.search.addEventListener("input", () => {
      this.query = this.search.value;
      this.active = 0;
      this.renderList();
    });
    this.element.addEventListener("keydown", (ev) => this.onKeyDown(ev));
  }

  get isOpen(): boolean {
    return !this.element.hidden;
  }

  open(options: BotModelOptions): void {
    this.options = options;
    this.tab = findProvider(options, options.provider)?.id ?? options.providers[0]?.id ?? "";
    this.query = "";
    this.search.value = "";
    this.note = null;
    this.element.hidden = false;
    this.active = this.currentRowIndex();
    this.render();
    this.search.focus();
  }

  close(): void {
    if (!this.isOpen) return;
    this.element.hidden = true;
    this.host.closed();
  }

  /** New state from the host (after a save or a refresh). Keeps the tab and the search text. */
  setOptions(options: BotModelOptions): void {
    this.options = options;
    if (!findProvider(options, this.tab)) {
      this.tab = findProvider(options, options.provider)?.id ?? options.providers[0]?.id ?? "";
    }
    if (this.isOpen) this.render();
  }

  setBusy(busy: boolean): void {
    this.busy = busy;
    if (this.isOpen) this.render();
  }

  setNote(note: ModelMenuNote | null): void {
    this.note = note;
    if (this.isOpen) this.renderNote();
  }

  private provider(): ModelProvider | undefined {
    return this.options ? findProvider(this.options, this.tab) : undefined;
  }

  /** The Bot's model when the open tab is the Bot's provider; else nothing is chosen there. */
  private onBotProvider(): boolean {
    return !!this.options && this.options.provider === this.tab;
  }

  private visibleModels(provider: ModelProvider): ModelChoice[] {
    const q = this.query.trim().toLowerCase();
    if (!q) return provider.models;
    return provider.models.filter(
      (m) => m.label.toLowerCase().includes(q) || m.id.toLowerCase().includes(q),
    );
  }

  private currentRowIndex(): number {
    const provider = this.provider();
    if (!provider || !this.options || !this.onBotProvider()) return 0;
    const idx = provider.models.findIndex((m) => m.id === this.options?.model);
    return idx >= 0 ? idx : 0;
  }

  private render(): void {
    this.renderRail();
    this.renderList();
    this.renderEfforts();
    this.renderNote();
  }

  private renderRail(): void {
    clearElement(this.rail);
    for (const provider of this.options?.providers ?? []) {
      const title = provider.installed ? provider.label : `${provider.label} (not installed)`;
      const btn = el(
        "button",
        {
          className: "bs-model-rail-btn",
          attrs: {
            type: "button",
            title,
            "aria-label": title,
            "aria-pressed": String(provider.id === this.tab),
            "data-model-provider": provider.id,
            "data-installed": String(provider.installed),
          },
          onClick: () => {
            this.tab = provider.id;
            this.query = "";
            this.search.value = "";
            this.active = this.currentRowIndex();
            this.render();
            this.search.focus();
          },
        },
        [providerIcon(provider.id)],
      );
      this.rail.appendChild(btn);
    }
  }

  private renderList(): void {
    clearElement(this.list);
    this.rows = [];
    const provider = this.provider();
    if (!provider || !this.options) return;
    const onBot = this.onBotProvider();
    const current = onBot ? (this.options.model ?? null) : undefined;
    // A Bot stays on its provider even when the CLI is gone; another provider needs its CLI.
    const usable = provider.installed || onBot;
    const disabled = this.busy || !usable;
    const isApi = provider.id.startsWith("api:");

    const addRow = (
      model: string | null,
      label: string,
      opts: { muted?: boolean; custom?: boolean } = {},
    ): void => {
      const index = this.rows.length;
      this.rows.push({ model });
      const checked = current !== undefined && current === model && !opts.custom;
      const row = el(
        "button",
        {
          className: "bs-model-row",
          attrs: {
            type: "button",
            "aria-pressed": String(checked),
            "data-active": String(index === this.active),
            ...(opts.muted ? { "data-muted": "true" } : {}),
            ...(opts.custom
              ? { "data-model-custom": model ?? "" }
              : { "data-model-id": model ?? "" }),
            ...(disabled ? { disabled: "disabled" } : {}),
          },
          onClick: () => this.pickModel(model),
        },
        [
          el("span", { className: "bs-model-row-label", text: label }),
          el("span", { className: "bs-model-check", text: checked ? "✓" : "" }),
          index < 9 ? el("span", { className: "bs-model-key", text: `⌘${index + 1}` }) : null,
        ],
      );
      this.list.appendChild(row);
    };

    const models = this.visibleModels(provider);
    for (const model of models) addRow(model.id, model.label);

    const typed = this.query.trim();
    if (typed) {
      const known = provider.models.some(
        (m) => m.id.toLowerCase() === typed.toLowerCase() || m.label.toLowerCase() === typed.toLowerCase(),
      );
      if (provider.custom_models && !known) addRow(typed, `Use “${typed}”`, { custom: true });
    } else if (!isApi) {
      addRow(null, `${provider.label} default`, { muted: true });
    }
    if (current && !findModel(provider, current) && !typed) {
      // The Bot runs a model the user typed earlier: show it, checked.
      addRow(current, current);
    }
    if (this.rows.length === 0) {
      this.list.appendChild(
        el("div", { className: "bs-model-empty", text: "No model matches." }),
      );
    }
    if (this.active >= this.rows.length) this.active = Math.max(0, this.rows.length - 1);
  }

  private renderEfforts(): void {
    clearElement(this.efforts);
    const provider = this.provider();
    const options = this.options;
    const levels =
      provider && options && this.onBotProvider()
        ? effortsFor(provider, options.model ?? null)
        : [];
    this.efforts.hidden = levels.length === 0;
    if (!provider || !options || levels.length === 0) return;
    this.efforts.appendChild(el("span", { className: "bs-model-efforts-title", text: "Effort" }));
    const row = el("div", { className: "bs-model-effort-row" });
    const current = options.effort ?? null;
    const add = (effort: ReasoningEffort | null, label: string, name: string): void => {
      row.appendChild(
        el("button", {
          className: "bs-model-effort",
          text: label,
          attrs: {
            type: "button",
            title: name,
            "aria-label": name,
            "aria-pressed": String(current === effort),
            "data-effort": effort ?? "",
            ...(this.busy ? { disabled: "disabled" } : {}),
          },
          onClick: () =>
            this.host.pick({
              provider: provider.id,
              model: options.model ?? null,
              effort,
            }),
        }),
      );
    };
    add(null, "Default", `${provider.label} default effort`);
    for (const level of levels) add(level, effortLabel(level), `${effortName(level)} effort`);
    this.efforts.appendChild(row);
  }

  private renderNote(): void {
    const provider = this.provider();
    let note = this.note;
    if (!note && provider && !provider.installed) {
      note = {
        kind: "warning",
        text: this.onBotProvider()
          ? `The ${provider.label} CLI is not installed. This Bot cannot answer until it is.`
          : `The ${provider.label} CLI is not installed. Install it to use these models.`,
      };
    }
    if (!note && this.options?.pending_config_trust) {
      note = {
        kind: "warning",
        text: "This Bot's settings wait for your approval. The Bot runs again after you approve them.",
      };
    }
    this.noteEl.hidden = !note;
    this.noteEl.textContent = note?.text ?? "";
    this.noteEl.dataset.kind = note?.kind ?? "info";
  }

  private pickModel(model: string | null): void {
    const provider = this.provider();
    if (!provider || !this.options || this.busy) return;
    if (!provider.installed && !this.onBotProvider()) return;
    // Keep the reasoning level when the new model has it.
    const kept = this.options.effort ?? null;
    const effort = kept && effortsFor(provider, model).includes(kept) ? kept : null;
    this.host.pick({ provider: provider.id, model, effort });
  }

  private onKeyDown(ev: KeyboardEvent): void {
    if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      this.close();
      return;
    }
    if ((ev.metaKey || ev.ctrlKey) && /^[1-9]$/.test(ev.key)) {
      const row = this.rows[Number(ev.key) - 1];
      if (row) {
        ev.preventDefault();
        this.pickModel(row.model);
      }
      return;
    }
    // Arrow keys and Enter work the model list from the search field.
    if (ev.target !== this.search) return;
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      const count = this.rows.length;
      if (count === 0) return;
      this.active = (this.active + (ev.key === "ArrowDown" ? 1 : count - 1)) % count;
      this.renderList();
      return;
    }
    if (ev.key === "Enter") {
      ev.preventDefault();
      const row = this.rows[this.active];
      if (row) this.pickModel(row.model);
    }
  }
}
