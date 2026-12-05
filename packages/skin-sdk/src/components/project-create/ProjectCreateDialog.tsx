import { useState, type FormEvent, type ReactNode } from "react";
import { pendingConfigTrustNotice } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId, ProjectManifest } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { projectIdFromName } from "../../utils/project-id.js";
import { BotPicker } from "./BotPicker.js";
import { FolderField } from "./FolderField.js";
import { useDirtyChange } from "../../hooks/useDirtyChange.js";
import "./ProjectCreateDialog.css";

export interface ProjectCreateDialogProps {
  /**
   * The Project was saved. `notice` is a text for the user when the host saved the Project
   * but waits for the user to trust its configuration; otherwise `null`.
   */
  onCreated?: (projectId: ProjectId, notice: string | null) => void;
  /** The dialog finished its work (it runs after `onCreated`): close the dialog. */
  onDone?: () => void;
  /** The user pressed "Cancel". */
  onCancel?: () => void;
  /**
   * The form started (`true`) or stopped (`false`) to hold input that a close would lose.
   * Ask the user before you close a dirty dialog.
   */
  onDirtyChange?: (dirty: boolean) => void;
}

/**
 * The "New Project" popup: a name, local folders as context, and the Bots that work in the
 * Project. Saves with `project_save_manifest`.
 */
export function ProjectCreateDialog(props: ProjectCreateDialogProps): ReactNode {
  const client = useSkinClient();
  // Every Bot on this Node, not only the Bots of one Project (a Bot can work in many Projects).
  const bots = useWorld().getBots();
  const [name, setName] = useState("");
  const [folders, setFolders] = useState<string[]>([]);
  const [folderDraft, setFolderDraft] = useState("");
  // `null` until the user picks: until then, every Bot is selected.
  const [pickedBots, setPickedBots] = useState<ReadonlySet<BotId> | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const chosenBots = pickedBots ?? new Set(bots.map((bot) => bot.id));
  useDirtyChange(!saving && (name.trim() !== "" || folders.length > 0), props.onDirtyChange);

  /** Moves the folder in the input into the list. Returns the list after the change. */
  function addFolder(): string[] {
    const path = folderDraft.trim();
    if (!path || folders.includes(path)) return folders;
    const next = [...folders, path];
    setFolders(next);
    setFolderDraft("");
    return next;
  }

  function toggleBot(botId: BotId, checked: boolean): void {
    const next = new Set(chosenBots);
    if (checked) next.add(botId);
    else next.delete(botId);
    setPickedBots(next);
  }

  async function create(): Promise<void> {
    const trimmed = name.trim();
    if (!trimmed) {
      setError("Give the Project a name.");
      return;
    }
    if (saving) return;
    // A folder still in the input counts.
    const allFolders = addFolder();
    const project_id = projectIdFromName(trimmed);
    const manifest: ProjectManifest = {
      project_id,
      name: trimmed,
      context: allFolders.map((path) => ({ kind: "local_dir", path })),
      bots: [...chosenBots],
    };
    setSaving(true);
    setError(null);
    try {
      const res = await client.project_save_manifest({ manifest });
      props.onCreated?.(
        res?.project_id ?? project_id,
        res?.pending_config_trust ? pendingConfigTrustNotice(res) : null,
      );
      setName("");
      setFolders([]);
      props.onDone?.();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setSaving(false);
    }
  }

  function onSubmit(ev: FormEvent<HTMLFormElement>): void {
    ev.preventDefault();
    void create();
  }

  return (
    <form className="bs-root bs-pc-form" noValidate onSubmit={onSubmit}>
      <div className="bs-pc-field">
        <label className="bs-pc-label">Name</label>
        <input
          className="bs-input"
          type="text"
          placeholder="e.g. Website relaunch"
          data-field="new-project-name"
          aria-label="Project name"
          autoComplete="off"
          value={name}
          onChange={(ev) => setName(ev.target.value)}
        />
      </div>

      <FolderField
        folders={folders}
        draft={folderDraft}
        onDraftChange={setFolderDraft}
        onAdd={addFolder}
        onRemove={(path) => setFolders(folders.filter((folder) => folder !== path))}
      />

      <BotPicker bots={bots} chosen={chosenBots} onToggle={toggleBot} />

      {error && <div className="bs-error">{error}</div>}

      <div className="bs-pc-actions">
        <button
          type="button"
          className="bs-btn"
          data-action="cancel-create-project"
          onClick={() => props.onCancel?.()}
        >
          Cancel
        </button>
        <button
          type="submit"
          className="bs-btn bs-btn-primary"
          data-action="create-project"
          disabled={saving}
        >
          {saving ? "Creating…" : "Create Project"}
        </button>
      </div>
    </form>
  );
}
