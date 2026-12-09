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

/** What the user chose in the popover. `null` means the provider's own default. */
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

/** The reasoning levels the user can pick for `model` of `provider`. */
export function effortsFor(provider: ModelProvider, model: string | null): ReasoningEffort[] {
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

/** One row of the model list. */
export interface ModelRow {
  /** `null`: the provider's own default model. */
  model: string | null;
  label: string;
  /** The Bot runs this model now. */
  checked: boolean;
  /** The row of the provider default. */
  muted?: boolean;
  /** The row that takes the model name the user typed in the search. */
  custom?: boolean;
}

/** The index in `provider.models` of the model the Bot runs, or 0. */
export function currentModelIndex(options: BotModelOptions, provider: ModelProvider): number {
  if (options.provider !== provider.id) return 0;
  return Math.max(0, provider.models.findIndex((m) => m.id === options.model));
}

/**
 * The rows of the model list of `provider`, for the search text `query`: the models that
 * match, then the typed name as a model of its own, or the provider default.
 */
export function modelRows(
  options: BotModelOptions,
  provider: ModelProvider,
  query: string,
): ModelRow[] {
  // The Bot's model is checked when the open tab is the Bot's provider; else nothing is
  // chosen there.
  const current = options.provider === provider.id ? (options.model ?? null) : undefined;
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
  } else {
    if (!provider.id.startsWith("api:")) {
      const label = `${provider.label} default`;
      rows.push({ model: null, label, checked: current === null, muted: true });
    }
    if (current && !findModel(provider, current)) {
      // The Bot runs a model the user typed earlier: show it, checked.
      rows.push({ model: current, label: current, checked: true });
    }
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
