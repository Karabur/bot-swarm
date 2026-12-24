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

const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/** The days of the last field of a cron expression, or `null` when they are not simple. */
function cronDays(field: string): string | null {
  if (field === "*") return "Every day";
  if (field === "1-5") return "Every weekday";
  if (field === "0,6" || field === "6,0") return "Every weekend";
  const days = field.split(",").map((day) => (/^[0-7]$/.test(day) ? DAYS[Number(day) % 7] : undefined));
  if (days.includes(undefined)) return null;
  const last = days.pop();
  return `Every ${days.length > 0 ? `${days.join(", ")} and ` : ""}${last}`;
}

/** A trigger in plain words: "Every weekday at 9:00". */
export function describeRoutine(trigger: TriggerSpec): string {
  switch (trigger.kind) {
    case "timer": {
      if (!trigger.cron) {
        const minutes = Math.round((trigger.interval_sec ?? 0) / 60);
        if (minutes < 1) return `Every ${trigger.interval_sec ?? 0} seconds`;
        if (minutes % 60 !== 0) return minutes === 1 ? "Every minute" : `Every ${minutes} minutes`;
        return minutes === 60 ? "Every hour" : `Every ${minutes / 60} hours`;
      }
      const [minute = "", hour = "", day, month, weekday = ""] = trigger.cron.trim().split(/\s+/);
      const days = day === "*" && month === "*" ? cronDays(weekday) : null;
      if (!days || !/^\d+$/.test(minute) || !/^\d+$/.test(hour)) return `On the schedule ${trigger.cron}`;
      return `${days} at ${hour}:${minute.padStart(2, "0")}`;
    }
    case "environment":
      return `When this happens: ${trigger.event.replaceAll(/[._]/g, " ")}`;
    case "integration":
      return `When ${trigger.connector} sends: ${trigger.event.replaceAll(/[._]/g, " ")}`;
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
