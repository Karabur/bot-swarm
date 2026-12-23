import { useRef, useState, type ReactNode } from "react";
import { useBotChats } from "../hooks/useBotChats.js";
import type { ChatListItem } from "../ipc.js";
import { useWorld } from "../sdk-context.js";
import type { BotId, ProjectId, SessionId, WorldBot } from "../types.js";
import { Icon } from "../ui/Icon.js";
import { NoProjectIcon, ProjectIcon } from "../ui/ProjectIcon.js";
import { StatusDot } from "../ui/StatusDot.js";
import { ApprovalBadge } from "./approvals/ApprovalBadge.js";
import { BOT_CHATS_SHOWN, ChatSessionGroup, ChatSessionRow } from "./ChatSessionGroup.js";
import { ChatStartPicker, NO_PROJECT_LABEL } from "./projects/ChatStartPicker.js";
import "./BotRoster.css";

export { BOT_CHATS_SHOWN };

export interface BotRosterProps {
  /**
   * Focus on one Project: only its Bots, and only their chats in it. Default: every Bot with
   * its chats in all Projects.
   */
  focusProjectId?: ProjectId;
  /** The Bot whose chat is open. */
  selectedBotId?: BotId;
  /** The chat that is open: a direct chat session of `selectedBotId`. Its row is selected. */
  selectedSessionId?: SessionId;
  /**
   * The user opened a chat of a Bot: a chat row, the Bot row (its most recent chat), a nested
   * Project row, or a new chat. `projectId` is the chat's Project (`null`: none).
   */
  onSelectChat?: (botId: BotId, sessionId: SessionId, projectId: ProjectId | null) => void;
  onEditBot?: (botId: BotId) => void;
  /**
   * The coordinator Bot (Crewmate): `"only"` lists just the coordinator, without the "Bots"
   * heading, so a skin can put it at the top of the sidebar; `"omit"` lists the other Bots.
   * Default: every Bot, the coordinator first.
   */
  coordinator?: "only" | "omit";
}

/**
 * The Bots, one row each, with their active chats grouped by Project (or "No Project" when not
 * linked to a Project), newest activity first. A click on a chat opens it; a click on the Bot
 * opens its most recent active chat; a click on a Project subgroup opens the most recent active
 * chat in that Project. The Bot's "new chat" button opens a picker of Projects, while each
 * Project subgroup's "new chat" button starts a new chat directly in that Project. Finished
 * chats move to the Bot's collapsed "Completed" group at the bottom.
 */
export function BotRoster(props: BotRosterProps): ReactNode {
  const world = useWorld();
  const only = props.coordinator === "only";
  const bots = world
    .getBots(props.focusProjectId)
    .filter((bot) => props.coordinator === undefined || (bot.coordinator === true) === only);
  const rows = bots.map((bot) => (
    <BotRow
      key={bot.id}
      bot={bot}
      focusProjectId={props.focusProjectId}
      selected={bot.id === props.selectedBotId}
      selectedSessionId={props.selectedSessionId}
      onSelectChat={(sessionId, projectId) => props.onSelectChat?.(bot.id, sessionId, projectId)}
      onEdit={() => props.onEditBot?.(bot.id)}
    />
  ));

  if (only) {
    if (bots.length === 0) return null;
    return <div className="bs-root bs-panel bs-roster bs-roster-coordinator">{rows}</div>;
  }
  return (
    <div className="bs-root bs-panel bs-roster">
      <div className="bs-section-head">
        <span className="bs-section-label">Bots</span>
      </div>
      {bots.length === 0 && (
        <div className="bs-muted bs-roster-empty">
          {props.focusProjectId ? "No Bots in this Project yet." : "No Bots yet."}
        </div>
      )}
      {rows}
    </div>
  );
}

/**
 * Groups unfinished chats by Project (`null` for chats not linked to a Project), keeping
 * newest-activity-first order for both the Project groups and the chats inside each group.
 */
function groupChatsByProject(
  chats: ChatListItem[],
): Array<{ projectId: ProjectId | null; chats: ChatListItem[] }> {
  const groups = new Map<ProjectId | null, ChatListItem[]>();
  for (const chat of chats) {
    const key = chat.project_id ?? null;
    const list = groups.get(key);
    if (list) list.push(chat);
    else groups.set(key, [chat]);
  }
  return Array.from(groups, ([projectId, list]) => ({ projectId, chats: list }));
}

function BotRow(props: {
  bot: WorldBot;
  focusProjectId?: ProjectId;
  /** This Bot's chat is open. */
  selected: boolean;
  selectedSessionId?: SessionId;
  onSelectChat: (sessionId: SessionId, projectId: ProjectId | null) => void;
  onEdit: () => void;
}): ReactNode {
  const { bot } = props;
  const world = useWorld();
  const { state, activeSessionCount } = world.getBotAggregateState(bot.id);
  const { chats: allChats = [] } = useBotChats(bot.id, props.focusProjectId);
  const chats = allChats.filter((c) => c.finished_at_ms == null);
  const completed = allChats.filter((c) => c.finished_at_ms != null);
  const [completedOpen, setCompletedOpen] = useState(false);
  const [picking, setPicking] = useState(false);
  const newChatRef = useRef<HTMLButtonElement>(null);
  const subtitle =
    bot.activity && bot.activity !== "idle" ? bot.activity.replace(/_/g, " ") : (bot.role ?? "");
  const projects = world.getProjects();

  const openSessionId = props.selected ? props.selectedSessionId : undefined;
  const projectGroups = groupChatsByProject(chats);
  // Collapsed, the "Completed" group still shows the open chat.
  const shownCompleted = completedOpen
    ? completed
    : completed.filter((c) => c.session_id === openSessionId);
  const chatOpen =
    openSessionId !== undefined &&
    (chats.some((c) => c.session_id === openSessionId) ||
      shownCompleted.some((c) => c.session_id === openSessionId));

  function openLatest(): void {
    // The most recent active chat; finished chats open only from the "Completed" group.
    const latest = chats.at(0);
    if (latest) props.onSelectChat(latest.session_id, latest.project_id ?? null);
    else setPicking(true);
  }

  return (
    <div className="bs-bot-group" data-bot-group={bot.id}>
      <div className="bs-row-wrap" data-popover-open={picking}>
        <button
          type="button"
          className="bs-nav-item bs-bot-card"
          data-bot-id={bot.id}
          data-selected={props.selected && !chatOpen}
          onClick={openLatest}
        >
          <div className="bs-nav-left">
            <StatusDot state={state} />
            <div className="bs-bot-meta">
              <span className="bs-bot-name">{bot.name}</span>
              {subtitle && <span className="bs-bot-sub">{subtitle}</span>}
            </div>
          </div>
          <div className="bs-nav-right">
            <ApprovalBadge bot_id={bot.id} project_id={props.focusProjectId} />
            <span className="bs-count-pill" data-session-count={activeSessionCount}>
              {activeSessionCount}
            </span>
          </div>
        </button>
        <div className="bs-row-actions">
          <button
            ref={newChatRef}
            type="button"
            className="bs-row-action"
            data-new-chat={bot.id}
            title={`New chat with ${bot.name}`}
            aria-label={`New chat with ${bot.name}`}
            aria-haspopup="dialog"
            aria-expanded={picking}
            onClick={() => setPicking(!picking)}
          >
            <Icon name="message-square-plus" />
          </button>
          <button
            type="button"
            className="bs-row-action bs-edit-trigger"
            data-edit-bot={bot.id}
            title={`Edit ${bot.name}`}
            aria-label={`Edit ${bot.name}`}
            onClick={props.onEdit}
          >
            <Icon name="pencil" />
          </button>
        </div>
      </div>
      {picking && (
        <ChatStartPicker
          subject={{ botId: bot.id }}
          anchorRef={newChatRef}
          onOpenChat={(_botId, projectId, sessionId) => {
            props.onSelectChat(sessionId, projectId);
          }}
          onClose={() => setPicking(false)}
        />
      )}
      {(projectGroups.length > 0 || completed.length > 0) && (
        <div className="bs-chat-list" role="group" aria-label={`Chats with ${bot.name}`}>
          {projectGroups.map(({ projectId, chats: groupChats }) => {
            const project = projectId !== null ? projects.find((p) => p.id === projectId) : undefined;
            const label = projectId === null ? NO_PROJECT_LABEL : (project?.name ?? projectId);
            const newChatLabel =
              projectId === null
                ? `New chat with ${bot.name} without a Project`
                : `New chat with ${bot.name} in ${label}`;
            return (
              <ChatSessionGroup
                key={projectId ?? ""}
                botId={bot.id}
                projectId={projectId}
                chats={groupChats}
                openSessionId={openSessionId}
                icon={projectId === null ? <NoProjectIcon /> : <ProjectIcon project={project} />}
                label={label}
                headerTitle={
                  projectId === null ? `${bot.name} · ${NO_PROJECT_LABEL}` : `${bot.name} in ${label}`
                }
                groupLabel={
                  projectId === null
                    ? `Chats with ${bot.name} without a Project`
                    : `Chats with ${bot.name} in ${label}`
                }
                newChatLabel={newChatLabel}
                groupAttrs={{ "data-bot-project-group": projectId ?? "" }}
                headerAttrs={{ "data-bot-project-id": projectId ?? "" }}
                newChatAttrs={{ "data-new-chat-bot-project": `${bot.id}:${projectId ?? ""}` }}
                onSelectChat={(sessionId) => props.onSelectChat(sessionId, projectId)}
              />
            );
          })}
          {completed.length > 0 && (
            <button
              type="button"
              className="bs-chat-row bs-chat-more bs-chat-completed-toggle"
              data-action="toggle-completed-chats"
              aria-expanded={completedOpen}
              onClick={() => setCompletedOpen(!completedOpen)}
            >
              <Icon name="chevron-right" className="bs-icon bs-chat-completed-chevron" />
              <span>Completed</span>
              <span className="bs-chat-completed-count">{completed.length}</span>
            </button>
          )}
          {shownCompleted.map((chat) => {
            const project = projects.find((p) => p.id === chat.project_id);
            return (
              <ChatSessionRow
                key={chat.session_id}
                chat={chat}
                finished
                open={chat.session_id === openSessionId}
                icon={chat.project_id ? <ProjectIcon project={project} /> : <NoProjectIcon />}
                titleTooltip={project ? `${chat.title} · ${project.name}` : chat.title}
                onSelect={() => props.onSelectChat(chat.session_id, chat.project_id ?? null)}
              />
            );
          })}
        </div>
      )}
    </div>
  );
}
