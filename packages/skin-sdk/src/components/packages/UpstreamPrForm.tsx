import type { ReactNode } from "react";
import type { PrFields } from "./useUpstreamPr.js";

export interface UpstreamPrFormProps {
  fields: PrFields;
  onChange: (key: keyof PrFields, value: string) => void;
  onSubmit: () => void;
  onCancel: () => void;
}

const TEXT_FIELDS: Array<{ key: keyof PrFields; placeholder: string }> = [
  { key: "upstream_owner", placeholder: "Upstream Owner" },
  { key: "upstream_repo", placeholder: "Upstream Repo" },
  { key: "branch_name", placeholder: "Branch Name" },
  { key: "title", placeholder: "PR Title" },
];

/** The form for an upstream pull request of a local package. Core sanitizes what is sent. */
export function UpstreamPrForm(props: UpstreamPrFormProps): ReactNode {
  const { fields, onChange } = props;
  return (
    <div className="bs-pr-form">
      {TEXT_FIELDS.map(({ key, placeholder }) => (
        <input
          key={key}
          className="bs-input"
          type="text"
          placeholder={placeholder}
          data-pr-field={key}
          value={fields[key]}
          onChange={(event) => onChange(key, event.target.value)}
        />
      ))}
      <textarea
        className="bs-textarea"
        placeholder="PR description (sanitized automatically)"
        data-pr-field="body"
        value={fields.body}
        onChange={(event) => onChange("body", event.target.value)}
      />
      <div className="bs-row">
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="submit-upstream-pr"
          onClick={props.onSubmit}
        >
          Submit Sanitized PR
        </button>
        <button type="button" className="bs-btn" onClick={props.onCancel}>
          Cancel
        </button>
      </div>
    </div>
  );
}
