import type { ReactNode } from "react";
import type { SettingFieldSchema } from "../../types.js";
import { parseNumber } from "./setting-values.js";

export interface SettingRowProps {
  /** The setting key. */
  name: string;
  field: SettingFieldSchema;
  value: unknown;
  onChange: (value: unknown) => void;
}

/** One setting: its label, its description and the input for its type. */
export function SettingRow(props: SettingRowProps): ReactNode {
  const { name, field } = props;
  return (
    <div className="bs-setting-row" data-setting-key={name} data-setting-type={field.type}>
      <label>{`${field.label ?? name}${field.required ? " *" : ""}`}</label>
      {field.description && <span className="bs-muted">{field.description}</span>}
      <SettingInput {...props} />
    </div>
  );
}

function SettingInput({ name, field, value, onChange }: SettingRowProps): ReactNode {
  switch (field.type) {
    case "boolean":
      return (
        <input
          type="checkbox"
          data-setting-input={name}
          checked={Boolean(value)}
          onChange={(event) => onChange(event.target.checked)}
        />
      );
    case "select":
      return (
        <select
          className="bs-select"
          data-setting-input={name}
          value={typeof value === "string" ? value : ""}
          onChange={(event) => onChange(event.target.value)}
        >
          {(field.options ?? []).map((option, index) => (
            <option key={index} value={option}>
              {option}
            </option>
          ))}
        </select>
      );
    case "number":
    case "integer": {
      const integer = field.type === "integer";
      // Not controlled: the typed text ("1.", "-") holds more than the number made from it.
      return (
        <input
          className="bs-input"
          type="number"
          step={integer ? "1" : "any"}
          data-setting-input={name}
          defaultValue={value === undefined || value === null ? "" : String(value)}
          onChange={(event) => onChange(parseNumber(event.target.value, integer))}
        />
      );
    }
    default:
      return (
        <input
          className="bs-input"
          type="text"
          data-setting-input={name}
          value={typeof value === "string" ? value : ""}
          onChange={(event) => onChange(event.target.value)}
        />
      );
  }
}
