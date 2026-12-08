import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { pendingConfigTrustNotice, type ProjectManifestView } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { ContextMountSpec, ProjectId, ProjectManifest } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { MountForm } from "./MountForm.js";
import { mergeMounts, summarizeMount } from "./mounts.js";
import "./ContextMountsManager.css";

export interface ContextMountsManagerProps {
  /** The Project whose context mounts are edited. */
  projectId?: ProjectId | null;
  /** Core took the save. `manifest` is the manifest that was sent. */
  onSaved?: (manifest: ProjectManifest) => void;
}

type LoadOutcome = { view: ProjectManifestView | null; error: string | null };

/** Configure the `local_dir`, `ssh_dir`, `google_drive` and `linear` mounts of a Project. */
export function ContextMountsManager(props: ContextMountsManagerProps): ReactNode {
  // The key gives each Project its own mounts and messages.
  return <MountsPanel key={props.projectId ?? ""} {...props} />;
}

function MountsPanel({ projectId, onSaved }: ContextMountsManagerProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const [mounts, setMounts] = useState<ContextMountSpec[]>([]);
  const [stored, setStored] = useState<ProjectManifestView | null>(null);
  const [loading, setLoading] = useState(Boolean(projectId));
  const [loadError, setLoadError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Kept in sync with `mounts` so an async `save()` after awaiting a load sees the latest list.
  const mountsRef = useRef(mounts);
  mountsRef.current = mounts;
  const loadPromiseRef = useRef<Promise<LoadOutcome> | null>(null);
  const activeLoadRef = useRef(0);

  const loadManifest = useCallback((): Promise<LoadOutcome> => {
    if (!projectId) return Promise.resolve({ view: null, error: null });
    const token = ++activeLoadRef.current;
    setLoading(true);
    const promise = client.project_read_manifest({ project_id: projectId }).then(
      (raw): LoadOutcome => {
        const view = raw ?? null;
        if (activeLoadRef.current === token) {
          const merged = mergeMounts(view?.manifest.context ?? [], mountsRef.current);
          mountsRef.current = merged;
          setMounts(merged);
          setStored(view);
          setLoading(false);
          setLoadError(null);
        }
        return { view, error: null };
      },
      (err: unknown): LoadOutcome => {
        const msg = errorMessage(err);
        if (activeLoadRef.current === token) {
          setLoading(false);
          setLoadError(msg);
        }
        return { view: null, error: msg };
      },
    );
    loadPromiseRef.current = promise;
    return promise;
  }, [client, projectId]);

  useEffect(() => {
    if (!projectId) return;
    void loadManifest();
    return () => {
      activeLoadRef.current += 1;
    };
  }, [projectId, loadManifest]);

  const save = async (): Promise<void> => {
    if (!projectId) {
      setError("Select a project before saving context mounts.");
      return;
    }
    setError(null);
    setStatus(null);
    // Never save over mounts this editor has not seen: wait for the initial load, or retry if it failed.
    const outcome = loadError && !loading ? await loadManifest() : await loadPromiseRef.current;
    if (outcome?.error) {
      setError(`Existing mounts could not be loaded, so nothing was saved: ${outcome.error}`);
      return;
    }
    const latestStored = outcome?.view ?? stored;
    const project = world.getProjects().find((p) => p.id === projectId);
    const manifest: ProjectManifest = {
      ...(latestStored?.manifest ?? {}),
      project_id: projectId,
      name: latestStored?.manifest.name || project?.name || projectId,
      context: mountsRef.current,
    };
    try {
      const res = await client.project_save_manifest({
        manifest,
        repo_path: latestStored?.repo_path ?? null,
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

  return (
    <div className="bs-root bs-panel bs-col bs-context-mounts">
      <div className="bs-header">
        <h3 className="bs-title">Context Mounts</h3>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="save-mounts"
          onClick={() => void save()}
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
            onClick={() => {
              const next = mounts.filter((_, i) => i !== index);
              mountsRef.current = next;
              setMounts(next);
            }}
          >
            Remove
          </button>
        </div>
      ))}

      <MountForm
        onAdd={(mount) => {
          setError(null);
          const next = [...mounts, mount];
          mountsRef.current = next;
          setMounts(next);
        }}
        onInvalid={setError}
      />
      {error && <div className="bs-error">{error}</div>}
      {status && <div className="bs-muted">{status}</div>}
    </div>
  );
}
