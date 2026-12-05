import { useEffect, useState, type ReactNode } from "react";
import { pendingConfigTrustNotice } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { ProjectId, ProjectManifest } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { MountForm } from "./MountForm.js";
import { summarizeMount } from "./mounts.js";
import { useContextMounts } from "./useContextMounts.js";
import "./ContextMountsManager.css";

export interface ContextMountsManagerProps {
  /** The Project whose context mounts are edited. */
  projectId?: ProjectId | null;
  /** Core took the save. `manifest` is the manifest that was sent. */
  onSaved?: (manifest: ProjectManifest) => void;
}

/** Configure the `local_dir`, `ssh_dir`, `google_drive` and `linear` mounts of a Project. */
export function ContextMountsManager(props: ContextMountsManagerProps): ReactNode {
  // The key gives each Project its own mounts and messages.
  return <MountsPanel key={props.projectId ?? ""} {...props} />;
}

function MountsPanel({ projectId, onSaved }: ContextMountsManagerProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const [{ mounts, stored, loading, loadError }, dispatch] = useContextMounts(projectId);
  /** The user pressed Save, and the save waits for the stored mounts. */
  const [saveWaiting, setSaveWaiting] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const save = async (): Promise<void> => {
    if (!projectId) return;
    if (loadError) {
      setError(`Existing mounts could not be loaded, so nothing was saved: ${loadError}`);
      return;
    }
    const project = world.getProjects().find((p) => p.id === projectId);
    // Start from the stored manifest and change only the mounts.
    const manifest: ProjectManifest = {
      ...(stored?.manifest ?? {}),
      project_id: projectId,
      name: stored?.manifest.name || project?.name || projectId,
      context: mounts,
    };
    try {
      const res = await client.project_save_manifest({
        manifest,
        repo_path: stored?.repo_path ?? null,
      });
      setStatus(
        res?.pending_config_trust ? pendingConfigTrustNotice(res) : "Context mounts saved.",
      );
    } catch (err) {
      setError(errorMessage(err));
      return;
    }
    onSaved?.(manifest);
  };

  const requestSave = (): void => {
    if (!projectId) {
      setError("Select a project before saving context mounts.");
      return;
    }
    setError(null);
    setStatus(null);
    // A save after a failed load tries the load again.
    if (loadError && !loading) dispatch({ type: "retryLoad" });
    setSaveWaiting(true);
  };

  // Never save over mounts this editor has not seen (review-3 U6): the save starts when the
  // load has ended, with the stored mounts already in `mounts`.
  useEffect(() => {
    if (!saveWaiting || loading) return;
    setSaveWaiting(false);
    void save();
  }, [saveWaiting, loading]);

  return (
    <div className="bs-root bs-panel bs-col bs-context-mounts">
      <div className="bs-header">
        <h3 className="bs-title">Context Mounts</h3>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="save-mounts"
          onClick={requestSave}
        >
          Save Manifest
        </button>
      </div>

      {stored?.repo_path && (
        <div className="bs-muted" data-testid="project-repo-path">
          {`Repository: ${stored.repo_path}`}
        </div>
      )}
      {loadError && (
        <div className="bs-error" data-testid="mounts-load-error">
          {`Could not load existing mounts: ${loadError}`}
        </div>
      )}

      {mounts.length === 0 && (
        <div className="bs-muted">
          {loading ? "Loading existing mounts…" : "No context mounts configured."}
        </div>
      )}
      {mounts.map((mount, index) => (
        <div key={index} className="bs-mount-card">
          <span>{summarizeMount(mount)}</span>
          <button
            type="button"
            className="bs-btn"
            data-remove-index={index}
            onClick={() => dispatch({ type: "remove", index })}
          >
            Remove
          </button>
        </div>
      ))}

      <MountForm
        onAdd={(mount) => {
          setError(null);
          dispatch({ type: "add", mount });
        }}
        onInvalid={setError}
      />
      {error && <div className="bs-error">{error}</div>}
      {status && <div className="bs-muted">{status}</div>}
    </div>
  );
}
