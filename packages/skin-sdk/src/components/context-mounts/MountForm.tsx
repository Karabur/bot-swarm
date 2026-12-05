import { useState, type ReactNode } from "react";
import type { ContextMountSpec } from "../../types.js";
import {
  EMPTY_MOUNT_DRAFT,
  MOUNT_FIELDS,
  MOUNT_KINDS,
  canMirror,
  mountFromDraft,
  type MountDraft,
  type MountKind,
} from "./mounts.js";

export interface MountFormProps {
  onAdd: (mount: ContextMountSpec) => void;
  /** The user pressed Add with a required value missing. `message` names the values. */
  onInvalid: (message: string) => void;
}

/** The form that adds one mount: a kind, the text inputs of that kind, and the Add button. */
export function MountForm({ onAdd, onInvalid }: MountFormProps): ReactNode {
  const [draft, setDraft] = useState<MountDraft>(EMPTY_MOUNT_DRAFT);

  const add = (): void => {
    const result = mountFromDraft(draft);
    if ("error" in result) {
      onInvalid(result.error);
      return;
    }
    onAdd(result.mount);
    setDraft({ kind: draft.kind, fields: {}, mirror: false });
  };

  return (
    <div className="bs-mount-form">
      <select
        className="bs-select bs-full"
        data-field="mount-kind"
        value={draft.kind}
        onChange={(event) =>
          setDraft({ ...draft, kind: event.target.value as MountKind, fields: {} })
        }
      >
        {MOUNT_KINDS.map(({ kind, label }) => (
          <option key={kind} value={kind}>
            {label}
          </option>
        ))}
      </select>
      {MOUNT_FIELDS[draft.kind].map(({ key, placeholder }) => (
        <input
          key={key}
          type="text"
          className="bs-input"
          placeholder={placeholder}
          data-mount-field={key}
          value={draft.fields[key] ?? ""}
          onChange={(event) =>
            setDraft({ ...draft, fields: { ...draft.fields, [key]: event.target.value } })
          }
        />
      ))}
      {canMirror(draft.kind) && (
        <label className="bs-row bs-full">
          <input
            type="checkbox"
            data-field="mount-mirror"
            checked={draft.mirror}
            onChange={(event) => setDraft({ ...draft, mirror: event.target.checked })}
          />
          <span>Enable local context-cache mirror</span>
        </label>
      )}
      <button type="button" className="bs-btn bs-full" data-action="add-mount" onClick={add}>
        + Add Mount
      </button>
    </div>
  );
}
