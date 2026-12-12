import { useRef, useState, type ReactNode } from "react";
import { useBotChats } from "../hooks/useBotChats.js";
import type { ChatListItem } from "../ipc.js";
import { useWorld } from "../sdk-context.js";
import type { BotId, ProjectId, SessionId, WorldBot } from "../types.js";
import { Icon } from "../ui/Icon.js";
import { ProjectIcon } from "../ui/ProjectIcon.js";
import { StatusDot } from "../ui/StatusDot.js";
import { ApprovalBadge } from "./approvals/ApprovalBadge.js";
import { ChatStartPicker } from "./projects/ChatStartPicker.js";
import "./BotRoster.css";

/** Chats listed under a Bot before "Show more". */
export const BOT_CHATS_SHOWN = 5;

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
   * The user opened a chat of a Bot: a chat row, the Bot row (its most recent chat), or a new
   * chat from the Bot's "new chat" picker. `projectId` is the chat's Project (`null`: none).
   */
  onSelectChat?: (botId: BotId, sessionId: SessionId, projectId: ProjectId | null) => void;
  onEditBot?: (botId: BotId) => void;
}

/**
 * The Bots, one row each, with their chats under them (newest first, each with the icon of its
 * Project). A click on a chat opens it; a click on the Bot opens its most recent chat. The
 * Bot's "new chat" button opens a picker of Projects; a Bot with no chat opens it too.
 */
export function BotRoster(props: BotRosterProps): ReactNode {
  const world = useWorld();
  const bots = world.getBots(props.focusProjectId);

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
      {bots.map((bot) => (
        <BotRow
          key={bot.id}
          bot={bot}
          focusProjectId={props.focusProjectId}
          selected={bot.id === props.selectedBotId}
          selectedSessionId={props.selectedSessionId}
          onSelectChat={(sessionId, projectId) => props.onSelectChat?.(bot.id, sessionId, projectId)}
          onEdit={() => props.onEditBot?.(bot.id)}
        />
      ))}
    </div>
  );
}

/**
 * The chats a Bot row shows: the first `BOT_CHATS_SHOWN`, or all when `expanded`. The open
 * chat is always shown, also when it is older.
 */
function visibleChats(
  chats: ChatListItem[],
  expanded: boolean,
  openSessionId: SessionId | undefined,
): ChatListItem[] {
  if (expanded || chats.length <= BOT_CHATS_SHOWN) return chats;
  const shown = chats.slice(0, BOT_CHATS_SHOWN);
  const open = chats.find((c) => c.session_id === openSessionId);
  return open && !shown.includes(open) ? [...shown, open] : shown;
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
  const { chats = [], reload } = useBotChats(bot.id, props.focusProjectId);
  const [expanded, setExpanded] = useState(false);
  const [picking, setPicking] = useState(false);
  const newChatRef = useRef<HTMLButtonElement>(null);
  const subtitle =
    bot.activity && bot.activity !== "idle" ? bot.activity.replace(/_/g, " ") : (bot.role ?? "");
  const projects = world.getProjects();

  const openSessionId = props.selected ? props.selectedSessionId : undefined;
  const shown = visibleChats(chats, expanded, openSessionId);
  const chatOpen = shown.some((c) => c.session_id === openSessionId);

  function openLatest(): void {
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
            reload();
            props.onSelectChat(sessionId, projectId);
          }}
          onClose={() => setPicking(false)}
        />
      )}
      {shown.length > 0 && (
        <div className="bs-chat-list" role="group" aria-label={`Chats with ${bot.name}`}>
          {shown.map((chat) => {
            const project = projects.find((p) => p.id === chat.project_id);
            return (
              <button
                key={chat.session_id}
                type="button"
                className="bs-chat-row"
                data-chat-session-id={chat.session_id}
                data-chat-project-id={chat.project_id ?? ""}
                data-selected={chat.session_id === openSessionId}
                aria-current={chat.session_id === openSessionId ? "true" : undefined}
                title={project ? `${chat.title} · ${project.name}` : chat.title}
                onClick={() => props.onSelectChat(chat.session_id, chat.project_id ?? null)}
              >
                <ProjectIcon project={project} />
                <span className="bs-chat-title">{chat.title}</span>
              </button>
            );
          })}
          {chats.length > BOT_CHATS_SHOWN && (
            <button
              type="button"
              className="bs-chat-row bs-chat-more"
              data-action="toggle-more-chats"
              aria-expanded={expanded}
              onClick={() => setExpanded(!expanded)}
            >
              {expanded ? "Show less" : "Show more"}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
