import type { KeyboardEvent, ReactNode } from "react";
import type { QuickCreate } from "./useQuickCreate.js";

export interface QuickCreateFormProps {
  form: QuickCreate;
}

/** One line below the Project list: a name and "Add". Enter adds, Escape closes. */
export function QuickCreateForm({ form }: QuickCreateFormProps): ReactNode {
  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "Enter") {
      ev.preventDefault();
      void form.submit();
    } else if (ev.key === "Escape") {
      form.close();
    }
  }

  return (
    <div className="bs-new-proj">
      <input
        className="bs-input"
        type="text"
        placeholder="Project name…"
        data-field="new-project-name"
        autoFocus
        value={form.name}
        onChange={(ev) => form.setName(ev.target.value)}
        onKeyDown={onKeyDown}
      />
      <button
        type="button"
        className="bs-btn bs-btn-primary"
        data-action="create-project"
        onClick={() => void form.submit()}
      >
        Add
      </button>
    </div>
  );
}
