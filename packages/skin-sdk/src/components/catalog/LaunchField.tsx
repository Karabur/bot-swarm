import type { ReactNode } from "react";
import type { LaunchParamField } from "../../types.js";
import { listText, parseList, type FieldOption } from "./launch-values.js";

export interface LaunchFieldProps {
  field: LaunchParamField;
  value: unknown;
  /** The choices of a `project`, `bot` or `select` field. `null` for the other kinds. */
  options: FieldOption[] | null;
  onChange: (value: unknown) => void;
}

/** One launch parameter: its label, its description and the input for its kind. */
export function LaunchField(props: LaunchFieldProps): ReactNode {
  const { field } = props;
  return (
    <div className="bs-field" data-field-name={field.name} data-field-kind={field.kind}>
      <label className="bs-field-label">{`${field.label}${field.required ? " *" : ""}`}</label>
      {field.description && <span className="bs-muted">{field.description}</span>}
      <LaunchInput {...props} />
    </div>
  );
}

function LaunchInput({ field, value, options, onChange }: LaunchFieldProps): ReactNode {
  const name = field.name;
  const text = typeof value === "string" ? value : "";

  if (options) {
    return (
      <select
        className="bs-select"
        data-input={name}
        value={text}
        onChange={(event) => onChange(event.target.value)}
      >
        {options.map((option, index) => (
          <option key={index} value={option.value}>
            {option.label}
          </option>
        ))}
      </select>
    );
  }

  switch (field.kind) {
    case "prompt":
      return (
        <textarea
          className="bs-textarea"
          data-input={name}
          value={text}
          onChange={(event) => onChange(event.target.value)}
        />
      );
    case "file_list":
    case "context_items":
      // Not controlled: the typed text ("a, b,") holds more than the list made from it.
      return (
        <input
          className="bs-input"
          type="text"
          placeholder="Comma-separated paths or refs"
          data-input={name}
          defaultValue={listText(value)}
          onChange={(event) => onChange(parseList(event.target.value))}
        />
      );
    case "boolean":
      return (
        <input
          type="checkbox"
          data-input={name}
          checked={Boolean(value)}
          onChange={(event) => onChange(event.target.checked)}
        />
      );
    case "number":
      // Not controlled: the typed text ("1.", "-") holds more than the number made from it.
      return (
        <input
          className="bs-input"
          type="number"
          data-input={name}
          defaultValue={value === undefined || value === null ? "" : String(value)}
          onChange={(event) =>
            onChange(event.target.value === "" ? undefined : Number(event.target.value))
          }
        />
      );
    default:
      return (
        <input
          className="bs-input"
          type="text"
          data-input={name}
          value={text}
          onChange={(event) => onChange(event.target.value)}
        />
      );
  }
}
