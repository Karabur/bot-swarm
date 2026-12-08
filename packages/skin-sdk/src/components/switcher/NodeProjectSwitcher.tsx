import { useState, type KeyboardEvent, type ReactNode } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { NodeId, ProjectId, WorldNode, WorldProject } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { errorMessage } from "../../utils/errors.js";
import { projectIdFromName } from "../../utils/project-id.js";
import "./NodeProjectSwitcher.css";

export interface NodeProjectSwitcherProps {
  /** The open Project. Default: the first Project of the node. */
  selectedProjectId?: ProjectId;
  /** The node whose Projects are listed. Default: the local node. */
  selectedNodeId?: NodeId;
  /** The user clicked a Project, or added one with the one-line form. */
  onSelectProject?: (projectId: ProjectId) => void;
  onSelectNode?: (nodeId: NodeId) => void;
  /**
   * The user asked for a new Project: open a "New Project" popup. Without this callback the
   * switcher shows its own one-line form (a name only).
   */
  onCreateProject?: () => void;
}

/** The Projects of a node, a button to add a Project, and the federated nodes. */
export function NodeProjectSwitcher(props: NodeProjectSwitcherProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const [creating, setCreating] = useState(false);
  const [draftName, setDraftName] = useState("");
  const [createError, setCreateError] = useState<string | null>(null);

  const nodes = world.getNodes();
  const activeNodeId =
    props.selectedNodeId ?? nodes.find((node) => node.is_local)?.id ?? nodes[0]?.id;
  const projects = world.getProjects(activeNodeId);
  const activeProjectId = props.selectedProjectId ?? projects[0]?.id;
  const createLabel = creating ? "Cancel" : "New Project";

  function requestCreate(): void {
    if (!creating && props.onCreateProject) {
      props.onCreateProject();
      return;
    }
    setCreating((value) => !value);
  }

  async function submitCreate(): Promise<void> {
    const trimmed = draftName.trim();
    if (!trimmed) return;
    const project_id = projectIdFromName(trimmed);
    setCreateError(null);
    try {
      await client.project_save_manifest({
        manifest: { project_id, name: trimmed, context: [] },
      });
      setCreating(false);
      setDraftName("");
      props.onSelectProject?.(project_id);
    } catch (err) {
      setCreateError(errorMessage(err));
    }
  }

  function onQuickCreateKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "Enter") {
      ev.preventDefault();
      void submitCreate();
    } else if (ev.key === "Escape") {
      setCreating(false);
    }
  }

  return (
    <div className="bs-root bs-panel bs-switcher">
      <div className="bs-section-head">
        <span className="bs-section-label">Projects</span>
        <button
          type="button"
          className="bs-icon-btn"
          data-action="toggle-create"
          title={createLabel}
          aria-label={createLabel}
          onClick={requestCreate}
        >
          <Icon name={creating ? "x" : "plus"} />
        </button>
      </div>

      <div className="bs-proj-list">
        {projects.map((project) => (
          <ProjectRow
            key={project.id}
            project={project}
            active={project.id === activeProjectId}
            onSelect={() => props.onSelectProject?.(project.id)}
          />
        ))}
        {projects.length === 0 && (
          <span className="bs-muted bs-switcher-empty">No Projects yet.</span>
        )}
      </div>

      {creating && (
        <div className="bs-new-proj">
          <input
            className="bs-input"
            type="text"
            placeholder="Project name…"
            data-field="new-project-name"
            autoFocus
            value={draftName}
            onChange={(ev) => setDraftName(ev.target.value)}
            onKeyDown={onQuickCreateKeyDown}
          />
          <button
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="create-project"
            onClick={() => void submitCreate()}
          >
            Add
          </button>
        </div>
      )}

      {nodes.length > 0 && (
        <div className="bs-node-strip">
          {nodes.map((node) => (
            <NodeChip
              key={node.id}
              node={node}
              active={node.id === activeNodeId}
              single={nodes.length === 1}
              onSelect={() => props.onSelectNode?.(node.id)}
            />
          ))}
        </div>
      )}

      {createError && <div className="bs-error">{createError}</div>}
    </div>
  );
}

function ProjectRow(props: {
  project: WorldProject;
  active: boolean;
  onSelect: () => void;
}): ReactNode {
  const { project } = props;
  const initial = (project.name.trim()[0] ?? "W").toUpperCase();
  return (
    <button
      type="button"
      className="bs-proj-row"
      data-project-id={project.id}
      data-active={props.active}
      onClick={props.onSelect}
    >
      <span className="bs-proj-title">
        <span className="bs-proj-glyph">{initial}</span>
        <span>{project.name}</span>
      </span>
      {project.pending_config_trust && <span className="bs-badge">review</span>}
    </button>
  );
}

function NodeChip(props: {
  node: WorldNode;
  active: boolean;
  single: boolean;
  onSelect: () => void;
}): ReactNode {
  const { node } = props;
  return (
    <button
      type="button"
      className="bs-node-chip"
      data-node-id={node.id}
      data-active={props.active}
      data-single={props.single}
      onClick={props.onSelect}
    >
      <StatusDot state={node.online ? "online" : "idle"} />
      <span>{node.name}</span>
    </button>
  );
}
