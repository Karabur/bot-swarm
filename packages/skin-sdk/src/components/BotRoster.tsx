import { useRef, useState, type ReactNode } from "react";
import { useBotChats } from "../hooks/useBotChats.js";
import type { ChatListItem } from "../ipc.js";
import { useSkinClient, useWorld } from "../sdk-context.js";
import type { BotId, ProjectId, SessionId, WorldBot } from "../types.js";
import { Icon } from "../ui/Icon.js";
import { ProjectIcon } from "../ui/ProjectIcon.js";
import { StatusDot } from "../ui/StatusDot.js";
import { errorMessage } from "../utils/errors.js";
import { ApprovalBadge } from "./approvals/ApprovalBadge.js";
import { ChatStartPicker } from "./projects/ChatStartPicker.js";
import "./BotRoster.css";

/** A chat in one of these states works or waits: it cannot be finished until it stops. */
const BUSY_STATES = new Set(["queued", "thinking", "acting", "waiting_input", "waiting_subagents"]);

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
  /**
   * The coordinator Bot (Crewmate): `"only"` lists just the coordinator, without the "Bots"
   * heading, so a skin can put it at the top of the sidebar; `"omit"` lists the other Bots.
   * Default: every Bot, the coordinator first.
   */
  coordinator?: "only" | "omit";
}

/**
 * The Bots, one row each, with their chats under them (newest first, each with the icon of its
 * Project). A click on a chat opens it; a click on the Bot opens its most recent active chat.
 * The Bot's "new chat" button opens a picker of Projects; a Bot with no active chat opens it
 * too. A chat's "Finish" button (on hover or focus) moves it to the Bot's "Completed" group,
 * the last item under the Bot, collapsed until the user opens it. The button is off while the
 * chat works or waits: the user stops it first.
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
  const client = useSkinClient();
  const { state, activeSessionCount } = world.getBotAggregateState(bot.id);
  const { chats: allChats = [], reload } = useBotChats(bot.id, props.focusProjectId);
  const chats = allChats.filter((c) => c.finished_at_ms == null);
  const completed = allChats.filter((c) => c.finished_at_ms != null);
  const [expanded, setExpanded] = useState(false);
  const [completedOpen, setCompletedOpen] = useState(false);
  const [picking, setPicking] = useState(false);
  const [finishError, setFinishError] = useState<string | null>(null);
  const newChatRef = useRef<HTMLButtonElement>(null);
  const subtitle =
    bot.activity && bot.activity !== "idle" ? bot.activity.replace(/_/g, " ") : (bot.role ?? "");
  const projects = world.getProjects();

  const openSessionId = props.selected ? props.selectedSessionId : undefined;
  const shown = visibleChats(chats, expanded, openSessionId);
  // Collapsed, the "Completed" group still shows the open chat.
  const shownCompleted = completedOpen
    ? completed
    : completed.filter((c) => c.session_id === openSessionId);
  const chatOpen = [...shown, ...shownCompleted].some((c) => c.session_id === openSessionId);

  function finish(chat: ChatListItem): void {
    setFinishError(null);
    client.chat_finish({ session_id: chat.session_id }).then(reload, (err: unknown) =>
      setFinishError(`Cannot finish the chat: ${errorMessage(err)}`),
    );
  }

  function chatRow(chat: ChatListItem, finished: boolean): ReactNode {
    const project = projects.find((p) => p.id === chat.project_id);
    const open = chat.session_id === openSessionId;
    const busy = BUSY_STATES.has(world.getSession(chat.session_id)?.state ?? "");
    return (
      <div key={chat.session_id} className="bs-chat-row-wrap">
        <button
          type="button"
          className="bs-chat-row"
          data-chat-session-id={chat.session_id}
          data-chat-project-id={chat.project_id ?? ""}
          data-chat-finished={finished}
          data-selected={open}
          aria-current={open ? "true" : undefined}
          title={project ? `${chat.title} · ${project.name}` : chat.title}
          onClick={() => props.onSelectChat(chat.session_id, chat.project_id ?? null)}
        >
          <ProjectIcon project={project} />
          <span className="bs-chat-title">{chat.title}</span>
        </button>
        {!finished && (
          <button
            type="button"
            className="bs-row-action bs-chat-row-action"
            data-finish-chat={chat.session_id}
            disabled={busy}
            title={busy ? "Stop the work in this chat to finish it" : "Finish chat"}
            aria-label={`Finish chat: ${chat.title}`}
            onClick={() => finish(chat)}
          >
            <Icon name="circle-check" />
          </button>
        )}
      </div>
    );
  }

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
            reload();
            props.onSelectChat(sessionId, projectId);
          }}
          onClose={() => setPicking(false)}
        />
      )}
      {(shown.length > 0 || completed.length > 0) && (
        <div className="bs-chat-list" role="group" aria-label={`Chats with ${bot.name}`}>
          {shown.map((chat) => chatRow(chat, false))}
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
          {shownCompleted.map((chat) => chatRow(chat, true))}
        </div>
      )}
      {finishError && (
        <div className="bs-chat-error" role="alert">
          {finishError}
        </div>
      )}
    </div>
  );
}
