import type { ReactNode } from "react";
import { Icon } from "../../ui/Icon.js";
import type { ModelRow } from "./model-options.js";

export interface ModelListProps {
  rows: ModelRow[];
  /** Index of the row that Enter picks. */
  activeIndex: number;
  disabled: boolean;
  /** `null`: the provider's own default model. */
  onPick: (model: string | null) => void;
}

/** The models of one provider in the model popover. The first nine have a ⌘ + digit key. */
export function ModelList({ rows, activeIndex, disabled, onPick }: ModelListProps): ReactNode {
  return (
    <div className="bs-model-list" role="group" aria-label="Model">
      {rows.map((row, index) => {
        const id = row.custom
          ? { "data-model-custom": row.model ?? "" }
          : { "data-model-id": row.model ?? "" };
        return (
          <button
            key={`${row.custom ? "typed" : "model"}:${row.model ?? ""}`}
            type="button"
            className="bs-model-row"
            aria-pressed={row.checked}
            data-active={index === activeIndex}
            data-muted={row.muted ? "true" : undefined}
            {...id}
            disabled={disabled}
            onClick={() => onPick(row.model)}
          >
            <span className="bs-model-row-label">{row.label}</span>
            <span className="bs-model-check">{row.checked && <Icon name="check" />}</span>
            {index < 9 && <span className="bs-model-key">⌘{index + 1}</span>}
          </button>
        );
      })}
      {rows.length === 0 && <div className="bs-model-empty">No model matches.</div>}
    </div>
  );
}
