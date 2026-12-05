import type { EnvEventKind, TriggerSpec } from "../../types.js";

export type TriggerKind = TriggerSpec["kind"];

/** The values of the form that adds a trigger. */
export interface TriggerDraft {
  kind: TriggerKind;
  /** Cron expression (timer), event name (environment) or connector (integration). */
  primary: string;
  /** Event name of an integration trigger. Not used by the other kinds. */
  secondary: string;
  /** The session prompt to run when the trigger fires. */
  prompt: string;
}

/** For each kind: its name in the kind menu, and the hint and first value of `primary`. */
export const TRIGGER_KINDS: ReadonlyArray<{
  kind: TriggerKind;
  label: string;
  placeholder: string;
  primary: string;
}> = [
  { kind: "timer", label: "Timer (cron)", placeholder: "Cron expression", primary: "0 9 * * 1-5" },
  {
    kind: "environment",
    label: "Environment Event",
    placeholder: "Event (screen.unlocked)",
    primary: "screen.unlocked",
  },
  {
    kind: "integration",
    label: "Integration Webhook/Socket",
    placeholder: "Connector (github)",
    primary: "github",
  },
];

const DEFAULT_INTEGRATION_EVENT = "pull_request.merged";
const DEFAULT_PROMPT = "Run scheduled check.";

/** The first values of the form for `kind`. The prompt does not depend on the kind. */
export function draftForKind(kind: TriggerKind, prompt = ""): TriggerDraft {
  const primary = TRIGGER_KINDS.find((k) => k.kind === kind)?.primary ?? "";
  return {
    kind,
    primary,
    secondary: kind === "integration" ? DEFAULT_INTEGRATION_EVENT : "",
    prompt,
  };
}

/** The trigger that `draft` describes. An empty input gets the default value of its kind. */
export function triggerFromDraft(draft: TriggerDraft): TriggerSpec {
  const action = { session_prompt: draft.prompt.trim() || DEFAULT_PROMPT };
  const primary = draft.primary.trim();
  switch (draft.kind) {
    case "timer":
      return { kind: "timer", cron: primary, action };
    case "environment":
      // The input is free text, so the event name is not checked against `EnvEventKind` here.
      return { kind: "environment", event: (primary || "screen.unlocked") as EnvEventKind, action };
    case "integration":
      return {
        kind: "integration",
        connector: primary || "github",
        event: draft.secondary.trim() || DEFAULT_INTEGRATION_EVENT,
        action,
      };
  }
}

/** One line of text for a trigger in the list. */
export function summarizeTrigger(trigger: TriggerSpec): string {
  switch (trigger.kind) {
    case "timer":
      return `timer · ${trigger.cron ?? `every ${trigger.interval_sec}s`}`;
    case "environment":
      return `environment · ${trigger.event}`;
    case "integration":
      return `integration · ${trigger.connector}:${trigger.event}`;
  }
}
