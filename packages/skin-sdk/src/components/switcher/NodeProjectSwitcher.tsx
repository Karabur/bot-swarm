import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { NodeId, ProjectId, WorldNode, WorldProject } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { QuickCreateForm } from "./QuickCreateForm.js";
import { useQuickCreate } from "./useQuickCreate.js";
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
  const world = useWorld();
  const quickCreate = useQuickCreate((projectId) => props.onSelectProject?.(projectId));
  const nodes = world.getNodes();
  const activeNodeId =
    props.selectedNodeId ?? nodes.find((node) => node.is_local)?.id ?? nodes[0]?.id;
  const projects = world.getProjects(activeNodeId);
  const activeProjectId = props.selectedProjectId ?? projects[0]?.id;
  const createLabel = quickCreate.open ? "Cancel" : "New Project";

  function requestCreate(): void {
    // A skin that shows the "New Project" popup takes the request.
    if (!quickCreate.open && props.onCreateProject) {
      props.onCreateProject();
      return;
    }
    quickCreate.toggle();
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
          <Icon name={quickCreate.open ? "x" : "plus"} />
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

      {quickCreate.open && <QuickCreateForm form={quickCreate} />}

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

      {quickCreate.error && <div className="bs-error">{quickCreate.error}</div>}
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
  /** True when this is the only node: then the chip is a label, with no "active" look. */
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
