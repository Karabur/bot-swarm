import { useState } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { ProjectId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { projectIdFromName } from "../../utils/project-id.js";

export interface QuickCreate {
  /** True while the one-line form shows. */
  open: boolean;
  /** The typed name. It stays when the form closes without a save. */
  name: string;
  /** The message of the last failed save, or `null`. */
  error: string | null;
  setName: (name: string) => void;
  toggle: () => void;
  close: () => void;
  /** Saves a Project with the typed name and no context, then closes the form. */
  submit: () => Promise<void>;
}

/** The state of the switcher's one-line "new Project" form. */
export function useQuickCreate(onCreated: (projectId: ProjectId) => void): QuickCreate {
  const client = useSkinClient();
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);

  async function submit(): Promise<void> {
    const trimmed = name.trim();
    if (!trimmed) return;
    const project_id = projectIdFromName(trimmed);
    setError(null);
    try {
      await client.project_save_manifest({
        manifest: { project_id, name: trimmed, context: [] },
      });
      setOpen(false);
      setName("");
      onCreated(project_id);
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  return {
    open,
    name,
    error,
    setName,
    toggle: () => setOpen((value) => !value),
    close: () => setOpen(false),
    submit,
  };
}
