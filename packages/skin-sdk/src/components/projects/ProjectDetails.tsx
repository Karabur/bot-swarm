import { useEffect, useState, type ReactNode } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { ContextMountSpec, ProjectId } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { GENERAL_LABEL, ProjectIcon, ProjectMark } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import type { IconName } from "../../utils/icons.js";
import "./projects.css";

export interface ProjectDetailsProps {
  /** The Project of the open chat. Nothing shows without one. */
  projectId?: ProjectId | null;
  /** "Manage" next to the context list: open the Project's context manager. */
  onManageContext?: (projectId: ProjectId) => void;
  /** "Browse" / clicking a context source: open the Project's Files space. */
  onOpenFiles?: (projectId: ProjectId) => void;
  /** "Delete" in the header: open the Project deletion confirmation. */
  onDeleteProject?: (projectId: ProjectId) => void;
}

/** One context source of a Project, as the details list shows it. */
export interface ContextItemView {
  icon: IconName;
  /** What it is: `Local folder`, `SSH`, `Google Drive`, `Linear`, or the connector. */
  kind: string;
  /** Where it is: a path, a host and path, a folder id, a team. */
  detail: string;
}

/** How the details list names a context source. */
export function contextItemView(mount: ContextMountSpec): ContextItemView {
  switch (mount.kind) {
    case "local_dir":
      return { icon: "folder", kind: mount.label || "Local folder", detail: mount.path };
    case "ssh_dir":
      return {
        icon: "server",
        kind: "SSH",
        detail: `${mount.user ? `${mount.user}@` : ""}${mount.host}:${mount.path}`,
      };
    case "google_drive":
      return { icon: "cloud", kind: "Google Drive", detail: mount.folder_id };
    case "linear":
      return {
        icon: "list-todo",
        kind: "Linear",
        detail: `${mount.team}${mount.project ? ` / ${mount.project}` : ""}`,
      };
    case "plugin":
      return { icon: "plug", kind: "Connector", detail: mount.connector_id };
  }
}

/**
 * The Project of the open chat, for a side panel: its icon, its name, and its context (the
 * `[[context]]` sources of `project.toml`) as a list. The Bots of the chat work with this
 * context.
 */
export function ProjectDetails({
  projectId,
  onManageContext,
  onOpenFiles,
  onDeleteProject,
}: ProjectDetailsProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const project = projectId ? world.getProjects().find((p) => p.id === projectId) : undefined;
  const [loaded, setLoaded] = useState<{
    projectId: ProjectId;
    items?: ContextMountSpec[];
    error?: string;
  }>();

  // Read again when the Project changes in the World (a save of its config or settings).
  useEffect(() => {
    if (!project) return;
    let cancelled = false;
    const id = project.id;
    client.project_read_manifest({ project_id: id }).then(
      (view) => {
        if (!cancelled) setLoaded({ projectId: id, items: view?.manifest.context ?? [] });
      },
      (err: unknown) => {
        if (!cancelled) setLoaded({ projectId: id, error: errorMessage(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, project]);

  if (!project) return null;
  const current = loaded?.projectId === project.id ? loaded : undefined;

  return (
    <section className="bs-root bs-proj-details" data-project-id={project.id} aria-label="Project">
      <header className="bs-proj-details-head">
        <ProjectIcon project={project} className="bs-proj-glyph bs-proj-details-icon" />
        <span className="bs-proj-details-name">{project.name}</span>
        {project.pending_config_trust && <span className="bs-badge">review</span>}
        {onDeleteProject && (
          <button
            type="button"
            className="bs-proj-details-delete"
            data-action="delete-project"
            title={`Delete ${project.name}`}
            aria-label={`Delete ${project.name}`}
            onClick={() => onDeleteProject(project.id)}
          >
            <Icon name="trash" />
          </button>
        )}
      </header>
      <div className="bs-section-head">
        <span className="bs-section-label">Context</span>
        <span className="bs-proj-details-links">
          {onOpenFiles && (
            <button
              type="button"
              className="bs-popover-link"
              data-action="browse-project-files"
              onClick={() => onOpenFiles(project.id)}
            >
              Files
            </button>
          )}
          {onManageContext && (
            <button
              type="button"
              className="bs-popover-link"
              data-action="manage-project-context"
              onClick={() => onManageContext(project.id)}
            >
              Manage
            </button>
          )}
        </span>
      </div>
      {current?.error && <div className="bs-error">{current.error}</div>}
      {current?.items && current.items.length === 0 && (
        <div className="bs-muted bs-proj-context-empty">No context sources yet.</div>
      )}
      {current?.items && current.items.length > 0 && (
        <ul className="bs-proj-context">
          {current.items.map((mount, index) => {
            const item = contextItemView(mount);
            return (
              <li key={index} className="bs-proj-context-item" data-context-kind={mount.kind}>
                <Icon name={item.icon} className="bs-proj-context-icon" />
                <span className="bs-proj-context-text">
                  <span className="bs-proj-context-kind">{item.kind}</span>
                  <span className="bs-proj-context-detail" title={item.detail}>
                    {item.detail}
                  </span>
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

/**
 * The side panel of a topic without a Project: "General" and the default working folder,
 * where the chat runs. Every Bot shares that folder.
 */
export function NoProjectDetails(): ReactNode {
  const client = useSkinClient();
  const [workdir, setWorkdir] = useState<{ path?: string; error?: string }>();

  useEffect(() => {
    let cancelled = false;
    client.default_workdir().then(
      (path) => {
        if (!cancelled) setWorkdir({ path });
      },
      (err: unknown) => {
        if (!cancelled) setWorkdir({ error: errorMessage(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client]);

  return (
    <section className="bs-root bs-proj-details" data-project-id="" aria-label="Project">
      <header className="bs-proj-details-head">
        <ProjectMark projectId={null} className="bs-proj-glyph bs-proj-details-icon" />
        <span className="bs-proj-details-name">{GENERAL_LABEL}</span>
      </header>
      <div className="bs-section-head">
        <span className="bs-section-label">Context</span>
      </div>
      {workdir?.error && <div className="bs-error">{workdir.error}</div>}
      {workdir?.path && (
        <ul className="bs-proj-context">
          <li className="bs-proj-context-item" data-context-kind="default_workdir">
            <Icon name="folder" className="bs-proj-context-icon" />
            <span className="bs-proj-context-text">
              <span className="bs-proj-context-kind">Default folder</span>
              <span className="bs-proj-context-detail" title={workdir.path}>
                {workdir.path}
              </span>
            </span>
          </li>
        </ul>
      )}
    </section>
  );
}
