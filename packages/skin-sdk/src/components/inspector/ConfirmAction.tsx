import type { ReactNode } from "react";
import { CONFIRM_TEXT, type InspectorAction } from "./inspector-actions.js";

export interface ConfirmActionProps {
  action: InspectorAction;
  onConfirm: () => void;
  /** The user chose "Back". */
  onDismiss: () => void;
}

/** Says what `action` will do and asks the user to confirm it. */
export function ConfirmAction({ action, onConfirm, onDismiss }: ConfirmActionProps): ReactNode {
  const copy = CONFIRM_TEXT[action];
  return (
    <div
      className="bs-col bs-confirm"
      role="alertdialog"
      data-confirm={action}
      aria-label={copy.question}
    >
      <div>{copy.question}</div>
      <div className="bs-row">
        <button
          type="button"
          className={action === "merge" ? "bs-btn bs-btn-success" : "bs-btn bs-btn-danger"}
          data-action="confirm-action"
          onClick={onConfirm}
        >
          {copy.button}
        </button>
        <button type="button" className="bs-btn" data-action="dismiss-confirm" onClick={onDismiss}>
          Back
        </button>
      </div>
    </div>
  );
}
