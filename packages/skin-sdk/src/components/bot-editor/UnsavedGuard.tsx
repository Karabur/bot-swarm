import type { ReactNode } from "react";
import type { BotId } from "../../types.js";

export interface UnsavedGuardProps {
  /** The Bot with the unsaved edits. */
  botId: BotId;
  /** The Bot that the editor opens after the user's answer. */
  targetBotId: BotId;
  onSave: () => void;
  onDiscard: () => void;
  onKeepEditing: () => void;
}

/** Asks what to do with unsaved edits before the editor opens another Bot (review-3 U12). */
export function UnsavedGuard(props: UnsavedGuardProps): ReactNode {
  return (
    <div className="bs-dirty-guard" role="alertdialog" data-testid="dirty-guard">
      <span>
        {`Unsaved changes to ${props.botId}. Save them before opening ${props.targetBotId}?`}
      </span>
      <button
        type="button"
        className="bs-btn bs-btn-primary"
        data-action="guard-save"
        onClick={props.onSave}
      >
        Save
      </button>
      <button type="button" className="bs-btn" data-action="guard-discard" onClick={props.onDiscard}>
        Discard
      </button>
      <button type="button" className="bs-btn" data-action="guard-keep" onClick={props.onKeepEditing}>
        Keep editing
      </button>
    </div>
  );
}
