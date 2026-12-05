import { useRef, type KeyboardEvent, type ReactNode } from "react";
import { Icon } from "../../ui/Icon.js";

export interface FolderFieldProps {
  folders: readonly string[];
  /** The path in the input that is not in the list yet. */
  draft: string;
  onDraftChange: (draft: string) => void;
  /** Move the draft into the list. */
  onAdd: () => void;
  onRemove: (path: string) => void;
}

/** The "Context" field: the local folders of the new Project, and an input to add one. */
export function FolderField(props: FolderFieldProps): ReactNode {
  const inputRef = useRef<HTMLInputElement>(null);

  function add(): void {
    props.onAdd();
    // Back to the input: the user can type the next folder.
    inputRef.current?.focus();
  }

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "Enter") {
      // Enter adds the folder; it must not submit the form.
      ev.preventDefault();
      add();
    }
  }

  return (
    <div className="bs-pc-field">
      <label className="bs-pc-label">Context</label>
      <p className="bs-pc-hint">
        Folders the Bots can read and work in. Add SSH, Google Drive or Linear sources later in
        Context.
      </p>
      <div className="bs-pc-list">
        {props.folders.map((path) => (
          <div key={path} className="bs-pc-item" data-folder={path}>
            <span>{path}</span>
            <button
              type="button"
              className="bs-pc-remove"
              aria-label={`Remove ${path}`}
              title="Remove"
              onClick={() => props.onRemove(path)}
            >
              <Icon name="x" className="" />
            </button>
          </div>
        ))}
      </div>
      <div className="bs-pc-row">
        <input
          ref={inputRef}
          className="bs-input"
          type="text"
          placeholder="~/code/my-repo"
          data-field="project-folder"
          aria-label="Folder path"
          value={props.draft}
          onChange={(ev) => props.onDraftChange(ev.target.value)}
          onKeyDown={onKeyDown}
        />
        <button type="button" className="bs-btn bs-with-icon" data-action="add-folder" onClick={add}>
          <Icon name="folder-plus" />
          Add
        </button>
      </div>
    </div>
  );
}
