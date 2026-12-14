import { useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldProject } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { ProjectIcon } from "../../ui/ProjectIcon.js";
import {
  PROJECT_WORKSPACE_TOPIC,
  canonicalChannelId,
  channelDisplayName,
} from "../../utils/channels.js";
import { errorMessage } from "../../utils/errors.js";
import { projectIdFromName } from "../../utils/project-id.js";
import { ApprovalBadge } from "../approvals/ApprovalBadge.js";
import { ChatStartPicker, type OpenChat } from "./ChatStartPicker.js";
import { ProjectIconPicker } from "./ProjectIconPicker.js";
import "./projects.css";

export interface ProjectListProps {
  /** The Project whose group chat is open. Its `#workspace` row is selected. */
  selectedProjectId?: ProjectId;
  /** The Project the sidebar is focused on. Its focus button stays on and shows it. */
  focusedProjectId?: ProjectId;
  /** The user clicked a Project: open its group chat, channel `channelId`. */
  onSelectProject?: (projectId: ProjectId, channelId: string) => void;
  /** The focus button of a Project: focus on it, or (`undefined`) end the focus. */
  onFocusProject?: (projectId: ProjectId | undefined) => void;
  /** A new chat started from a Project's "new chat" picker. */
  onOpenChat?: OpenChat;
  /**
   * The user asked for a new Project: open a "New Project" popup. Without this callback the
   * list shows its own one-line form (a name only).
   */
  onCreateProject?: () => void;
}

/**
 * The Projects of this node. Each row shows the Project's icon (a click picks another), its
 * name, and on hover a focus button and a "new chat" button. Under the row is the Project's
 * group chat channel, `# workspace`. A click on the channel or on the Project row opens the
 * group chat.
 */
export function ProjectList(props: ProjectListProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const [creating, setCreating] = useState(false);
  const [draftName, setDraftName] = useState("");
  const [createError, setCreateError] = useState<string | null>(null);

  const localNodeId = world.getNodes().find((node) => node.is_local)?.id;
  const projects = world.getProjects(localNodeId);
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
      props.onSelectProject?.(project_id, canonicalChannelId(PROJECT_WORKSPACE_TOPIC, project_id));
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
    <div className="bs-root bs-panel bs-projects">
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
            active={project.id === props.selectedProjectId}
            focused={project.id === props.focusedProjectId}
            onSelect={(channelId) => props.onSelectProject?.(project.id, channelId)}
            onToggleFocus={() =>
              props.onFocusProject?.(project.id === props.focusedProjectId ? undefined : project.id)
            }
            onOpenChat={props.onOpenChat}
          />
        ))}
        {projects.length === 0 && <span className="bs-muted bs-projects-empty">No Projects yet.</span>}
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

      {createError && <div className="bs-error">{createError}</div>}
    </div>
  );
}

function ProjectRow(props: {
  project: WorldProject;
  active: boolean;
  focused: boolean;
  /** Opens the group chat channel `channelId` of the Project. */
  onSelect: (channelId: string) => void;
  onToggleFocus: () => void;
  onOpenChat?: OpenChat;
}): ReactNode {
  const { project } = props;
  const channelId = canonicalChannelId(PROJECT_WORKSPACE_TOPIC, project.id);
  const channelName = channelDisplayName(channelId);
  const iconRef = useRef<HTMLButtonElement>(null);
  const newChatRef = useRef<HTMLButtonElement>(null);
  const [popover, setPopover] = useState<"icon" | "chat" | null>(null);
  const toggle = (which: "icon" | "chat"): void => setPopover((open) => (open === which ? null : which));
  const focusLabel = props.focused ? `Show all Projects` : `Focus on ${project.name}`;

  return (
    <div className="bs-proj-group" data-project-group={project.id}>
      <div
        className="bs-row-wrap bs-proj-item"
        data-project-id={project.id}
        data-active={props.active}
        data-focused={props.focused}
        data-popover-open={popover !== null}
      >
        <button
          type="button"
          className="bs-proj-row"
          data-action="select-project"
          title={`${project.name}: open #${channelName}`}
          onClick={() => props.onSelect(channelId)}
        >
          <span className="bs-proj-name">{project.name}</span>
          <span className="bs-nav-right">
            {project.pending_config_trust && <span className="bs-badge">review</span>}
            <ApprovalBadge project_id={project.id} />
          </span>
        </button>
        <button
          ref={iconRef}
          type="button"
          className="bs-proj-icon-btn"
          data-action="pick-project-icon"
          title={`Change the icon of ${project.name}`}
          aria-label={`Change the icon of ${project.name}`}
          aria-haspopup="dialog"
          aria-expanded={popover === "icon"}
          onClick={() => toggle("icon")}
        >
          <ProjectIcon project={project} />
        </button>
        <div className="bs-row-actions">
          <button
            type="button"
            className="bs-row-action bs-focus-btn"
            data-action="focus-project"
            aria-pressed={props.focused}
            title={focusLabel}
            aria-label={focusLabel}
            onClick={props.onToggleFocus}
          >
            <Icon name="focus" />
          </button>
          <button
            ref={newChatRef}
            type="button"
            className="bs-row-action"
            data-new-chat-project={project.id}
            title={`New chat in ${project.name}`}
            aria-label={`New chat in ${project.name}`}
            aria-haspopup="dialog"
            aria-expanded={popover === "chat"}
            onClick={() => toggle("chat")}
          >
            <Icon name="message-square-plus" />
          </button>
        </div>
        {popover === "icon" && (
          <ProjectIconPicker project={project} anchorRef={iconRef} onClose={() => setPopover(null)} />
        )}
        {popover === "chat" && (
          <ChatStartPicker
            subject={{ projectId: project.id }}
            anchorRef={newChatRef}
            onOpenChat={(...args) => props.onOpenChat?.(...args)}
            onClose={() => setPopover(null)}
          />
        )}
      </div>
      <div className="bs-proj-channels" role="group" aria-label={`Channels of ${project.name}`}>
        <button
          type="button"
          className="bs-chat-row bs-channel-row"
          data-action="open-channel"
          data-channel-id={channelId}
          data-selected={props.active}
          aria-current={props.active ? "true" : undefined}
          title={`${project.name}: group chat`}
          onClick={() => props.onSelect(channelId)}
        >
          <span className="bs-hash" aria-hidden="true">
            #
          </span>
          <span className="bs-chat-title">{channelName}</span>
        </button>
      </div>
    </div>
  );
}
