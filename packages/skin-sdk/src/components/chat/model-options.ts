import type { BotModelOptions, ModelChoice, ModelProvider, ReasoningEffort } from "../../types.js";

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

/** What the user chose in the popover. */
export interface ModelPick {
  provider: string;
  model: string | null;
  effort: ReasoningEffort | null;
}

export function findProvider(options: BotModelOptions, id: string): ModelProvider | undefined {
  return options.providers.find((p) => p.id === id);
}

function findModel(
  provider: ModelProvider | undefined,
  id: string | null | undefined,
): ModelChoice | undefined {
  return id ? provider?.models.find((m) => m.id === id) : undefined;
}

/** The concrete default model id of `provider`, if it lists any. */
export function defaultModelFor(provider: ModelProvider | undefined): string | null {
  return provider?.models[0]?.id ?? null;
}

/** The Bot's concrete model id: its configured model, or its provider's first listed model. */
export function resolvedModel(options: BotModelOptions): string | null {
  return options.model ?? defaultModelFor(findProvider(options, options.provider));
}

/** The reasoning levels the user can pick for `model` of `provider`. */
export function effortsFor(provider: ModelProvider, model: string | null): ReasoningEffort[] {
  if (provider.id.startsWith("api:")) return [];
  const listed = findModel(provider, model);
  // A model the user typed: every level, the CLI decides.
  return listed ? listed.efforts : ALL_EFFORTS;
}

/** The default reasoning level for `model` of `provider`, or `null` when it has no levels. */
export function defaultEffortFor(
  provider: ModelProvider | undefined,
  model: string | null,
): ReasoningEffort | null {
  const levels = provider ? effortsFor(provider, model) : [];
  if (levels.length === 0) return null;
  return levels.includes("medium") ? "medium" : (levels[0] ?? null);
}

/** The active reasoning level for `options`: the Bot's valid level, or the model's default level. */
export function resolvedEffort(
  options: BotModelOptions,
  provider: ModelProvider | undefined,
  model: string | null,
): ReasoningEffort | null {
  const levels = provider ? effortsFor(provider, model) : [];
  if (levels.length === 0) return null;
  if (options.effort && levels.includes(options.effort)) return options.effort;
  return defaultEffortFor(provider, model);
}

/** The texts of the indicator: `Fable 5.2` + `High`, or `Opus 5.5` + `Med`. */
export function modelIndicatorParts(options: BotModelOptions): {
  providerId: string;
  model: string;
  effort: string | null;
  title: string;
} {
  const provider = findProvider(options, options.provider);
  const providerLabel = provider?.label ?? options.provider;
  const modelId = resolvedModel(options);
  const listed = findModel(provider, modelId);
  let model: string;
  if (!modelId) {
    model = providerLabel;
  } else if (listed) {
    // "Claude Fable 5.2" on the Claude provider reads "Fable 5.2".
    const prefix = `${providerLabel} `;
    model = listed.label.startsWith(prefix) ? listed.label.slice(prefix.length) : listed.label;
  } else {
    model = modelId;
  }
  const activeEffort = resolvedEffort(options, provider, modelId);
  const effort = activeEffort ? effortLabel(activeEffort) : null;
  const full = modelId ? (listed?.label ?? modelId) : providerLabel;
  const effortText = activeEffort ? `, effort ${effortName(activeEffort).toLowerCase()}` : "";
  return {
    providerId: options.provider,
    model,
    effort,
    title: `Model: ${full}${effortText}. Click to change.`,
  };
}

/** One row of the model list. */
export interface ModelRow {
  model: string;
  label: string;
  /** The Bot runs this model now. */
  checked: boolean;
  /** The row that takes the model name the user typed in the search. */
  custom?: boolean;
}

/** The index in `provider.models` of the model the Bot runs, or 0. */
export function currentModelIndex(options: BotModelOptions, provider: ModelProvider): number {
  if (options.provider !== provider.id) return 0;
  const active = resolvedModel(options);
  return Math.max(0, provider.models.findIndex((m) => m.id === active));
}

/**
 * The rows of the model list of `provider`, for the search text `query`: the models that
 * match, then the typed name as a model of its own.
 */
export function modelRows(
  options: BotModelOptions,
  provider: ModelProvider,
  query: string,
): ModelRow[] {
  // The Bot's model is checked when the open tab is the Bot's provider; else nothing is
  // chosen there.
  const current = options.provider === provider.id ? resolvedModel(options) : undefined;
  const typed = query.trim();
  const needle = typed.toLowerCase();
  const rows: ModelRow[] = provider.models
    .filter((m) => m.label.toLowerCase().includes(needle) || m.id.toLowerCase().includes(needle))
    .map((m) => ({ model: m.id, label: m.label, checked: current === m.id }));

  if (typed) {
    const known = provider.models.some(
      (m) => m.id.toLowerCase() === needle || m.label.toLowerCase() === needle,
    );
    if (provider.custom_models && !known) {
      rows.push({ model: typed, label: `Use “${typed}”`, checked: false, custom: true });
    }
  } else if (current && !findModel(provider, current)) {
    // The Bot runs a model the user typed earlier: show it, checked.
    rows.push({ model: current, label: current, checked: true });
  }
  return rows;
}

/** A line of text at the bottom of the popover. */
export interface ModelNote {
  kind: "info" | "warning" | "error";
  text: string;
}

/** What the popover says about `provider` when the last save left nothing to say. */
export function providerNote(options: BotModelOptions, provider: ModelProvider): ModelNote | null {
  if (!provider.installed) {
    return {
      kind: "warning",
      text:
        options.provider === provider.id
          ? `The ${provider.label} CLI is not installed. This Bot cannot answer until it is.`
          : `The ${provider.label} CLI is not installed. Install it to use these models.`,
    };
  }
  if (options.pending_config_trust) {
    return {
      kind: "warning",
      text: "This Bot's settings wait for your approval above the message box. The Bot runs again after you approve them.",
    };
  }
  return null;
}
