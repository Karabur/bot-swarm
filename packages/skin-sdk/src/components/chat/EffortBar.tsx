import type { ReactNode } from "react";
import type { ReasoningEffort } from "../../types.js";
import { effortLabel, effortName } from "./model-options.js";

export interface EffortBarProps {
  /** The levels of the Bot's model, lowest first. Empty: the bar does not show. */
  levels: ReasoningEffort[];
  /** The Bot's level. `null`: the provider's own default. */
  current: ReasoningEffort | null;
  providerLabel: string;
  disabled: boolean;
  onPick: (effort: ReasoningEffort | null) => void;
}

/** The reasoning levels of the chosen model: one row below the model list. */
export function EffortBar(props: EffortBarProps): ReactNode {
  const { levels, current, disabled, onPick } = props;

  const level = (effort: ReasoningEffort | null, label: string, name: string): ReactNode => (
    <button
      key={effort ?? ""}
      type="button"
      className="bs-model-effort"
      title={name}
      aria-label={name}
      aria-pressed={current === effort}
      data-effort={effort ?? ""}
      disabled={disabled}
      onClick={() => onPick(effort)}
    >
      {label}
    </button>
  );

  return (
    <div className="bs-model-efforts" role="group" aria-label="Effort" hidden={levels.length === 0}>
      {levels.length > 0 && (
        <>
          <span className="bs-model-efforts-title">Effort</span>
          <div className="bs-model-effort-row">
            {level(null, "Default", `${props.providerLabel} default effort`)}
            {levels.map((effort) => level(effort, effortLabel(effort), `${effortName(effort)} effort`))}
          </div>
        </>
      )}
    </div>
  );
}
