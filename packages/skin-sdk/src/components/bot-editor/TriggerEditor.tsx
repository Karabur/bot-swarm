import type { ReactNode } from "react";
import type { TriggerSpec } from "../../types.js";
import {
  TRIGGER_KINDS,
  draftForKind,
  summarizeTrigger,
  triggerFromDraft,
  type TriggerDraft,
  type TriggerKind,
} from "./triggers.js";

export interface TriggerEditorProps {
  triggers: TriggerSpec[];
  /** `bot.toml` was edited by hand: the list cannot change until the workspace is saved. */
  locked: boolean;
  /** The values of the add form. The parent holds them, so they stay when the tab closes. */
  draft: TriggerDraft;
  onDraftChange: (draft: TriggerDraft) => void;
  onAdd: (trigger: TriggerSpec) => void;
  onRemove: (index: number) => void;
}

/** The `[[triggers]]` of a Bot: the list, and a form that adds one. */
export function TriggerEditor(props: TriggerEditorProps): ReactNode {
  const { draft, locked, onDraftChange } = props;
  const placeholder = TRIGGER_KINDS.find((k) => k.kind === draft.kind)?.placeholder;

  return (
    <>
      {locked && (
        <div className="bs-muted" data-testid="triggers-locked">
          bot.toml was edited by hand. Save the workspace to refresh this list before adding or
          removing triggers.
        </div>
      )}
      {props.triggers.map((trigger, index) => (
        <div key={index} className="bs-trigger-row">
          <span>{summarizeTrigger(trigger)}</span>
          <button
            type="button"
            className="bs-btn"
            data-remove-trigger={index}
            disabled={locked}
            onClick={() => props.onRemove(index)}
          >
            Remove
          </button>
        </div>
      ))}

      <select
        className="bs-select"
        data-field="trigger-kind"
        value={draft.kind}
        onChange={(event) =>
          onDraftChange(draftForKind(event.target.value as TriggerKind, draft.prompt))
        }
      >
        {TRIGGER_KINDS.map(({ kind, label }) => (
          <option key={kind} value={kind}>
            {label}
          </option>
        ))}
      </select>
      <input
        type="text"
        className="bs-input"
        placeholder={placeholder}
        data-field="trigger-primary"
        value={draft.primary}
        onChange={(event) => onDraftChange({ ...draft, primary: event.target.value })}
      />
      {draft.kind === "integration" && (
        <input
          type="text"
          className="bs-input"
          placeholder="Event (e.g. pull_request.merged)"
          data-field="trigger-secondary"
          value={draft.secondary}
          onChange={(event) => onDraftChange({ ...draft, secondary: event.target.value })}
        />
      )}
      <input
        type="text"
        className="bs-input"
        placeholder="Session prompt when triggered"
        data-field="trigger-prompt"
        value={draft.prompt}
        onChange={(event) => onDraftChange({ ...draft, prompt: event.target.value })}
      />
      <button
        type="button"
        className="bs-btn"
        data-action="add-trigger"
        disabled={locked}
        onClick={() => props.onAdd(triggerFromDraft(draft))}
      >
        + Add Trigger
      </button>
    </>
  );
}
