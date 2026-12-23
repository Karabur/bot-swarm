import { useEffect, useState, type ReactNode } from "react";
import type { ProjectDeleteResult, ProjectManifestView } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { ProjectId, SessionState } from "../../types.js";
import { ProjectIcon } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import "./projects.css";

const TERMINAL_STATES: ReadonlySet<SessionState> = new Set(["completed", "failed", "cancelled"]);

export interface ProjectDeleteDialogProps {
  /** The Project to delete. */
  projectId: ProjectId;
  /** Called after Core removes the Project. */
  onDeleted?: (result: ProjectDeleteResult) => void;
  /** The dialog finished its work (runs after `onDeleted`): close the dialog. */
  onDone?: () => void;
  /** The user pressed "Cancel". */
  onCancel?: () => void;
}

/**
 * Confirmation dialog for deleting a Project: keeps the target, scope, and consequences visible
 * where the user decides. Local repositories, mounted folders, and global Bots stay untouched.
 */
export function ProjectDeleteDialog(props: ProjectDeleteDialogProps): ReactNode {
  const { projectId, onDeleted, onDone, onCancel } = props;
  const client = useSkinClient();
  const world = useWorld();
  const project = world.getProjects().find((p) => p.id === projectId);
  const [manifest, setManifest] = useState<ProjectManifestView | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setManifest(null);
    client.project_read_manifest({ project_id: projectId }).then(
      (view) => {
        if (!cancelled) setManifest(view ?? null);
      },
      () => {
        if (!cancelled) setManifest(null);
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, projectId]);

  const activeSessions = world
    .getSessions({ projectId })
    .filter((s) => !TERMINAL_STATES.has(s.state));
  const activeCount = activeSessions.length;
  const displayName = project?.name ?? manifest?.manifest.name ?? projectId;
  const repoPath = manifest?.repo_path ?? null;

  async function confirmDelete(): Promise<void> {
    if (deleting) return;
    setDeleting(true);
    setError(null);
    try {
      const result = await client.project_delete({ project_id: projectId });
      onDeleted?.(result);
      onDone?.();
    } catch (err) {
      setError(errorMessage(err));
      setDeleting(false);
    }
  }

  return (
    <div className="bs-root bs-proj-delete" data-project-id={projectId}>
      <div className="bs-proj-delete-target">
        {project && <ProjectIcon project={project} className="bs-proj-glyph bs-proj-details-icon" />}
        <div className="bs-proj-delete-meta">
          <span className="bs-proj-delete-name">{displayName}</span>
          <span className="bs-proj-delete-id">{projectId}</span>
        </div>
      </div>

      {activeCount > 0 && (
        <div className="bs-banner" role="status" data-testid="delete-active-warning">
          {activeCount === 1
            ? "1 active session in this Project will be stopped."
            : `${activeCount} active sessions in this Project will be stopped.`}
        </div>
      )}

      <div className="bs-proj-delete-scope">
        <p className="bs-proj-delete-lead">
          {`Delete "${displayName}" from Bot Swarm? This cannot be undone.`}
        </p>
        <ul className="bs-proj-delete-list">
          <li>
            Removes the Project, its <strong>#workspace</strong> group chat, its direct chats,
            task history, and recent files list.
          </li>
          {repoPath ? (
            <li>
              Your repository at <code className="bs-md-inline-code">{repoPath}</code> and its{" "}
              <code className="bs-md-inline-code">.bot-swarm/</code> folder stay untouched on disk.
            </li>
          ) : (
            <li>
              Removes Project notes and settings stored inside Bot Swarm. Connected local folders
              stay untouched on disk.
            </li>
          )}
          <li>Global Bots stay intact and are only detached from this Project.</li>
        </ul>
      </div>

      {error && <div className="bs-error">{error}</div>}

      <div className="bs-proj-delete-actions">
        <button
          type="button"
          className="bs-btn"
          data-action="cancel-delete-project"
          disabled={deleting}
          onClick={() => onCancel?.()}
        >
          Cancel
        </button>
        <button
          type="button"
          className="bs-btn bs-btn-danger"
          data-action="confirm-delete-project"
          disabled={deleting}
          onClick={() => void confirmDelete()}
        >
          {deleting ? "Deleting…" : "Delete Project"}
        </button>
      </div>
    </div>
  );
}
