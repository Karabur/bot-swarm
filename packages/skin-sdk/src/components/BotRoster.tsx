import { useState, type ReactNode } from "react";
import { useBotChats } from "../hooks/useBotChats.js";
import type { ChatListItem } from "../ipc.js";
import { useSkinClient, useWorld } from "../sdk-context.js";
import type { BotId, ProjectId, SessionId, WorldBot } from "../types.js";
import { Icon } from "../ui/Icon.js";
import { StatusDot } from "../ui/StatusDot.js";
import { PROJECT_WORKSPACE_TOPIC, canonicalChannelId } from "../utils/channels.js";
import { errorMessage } from "../utils/errors.js";
import { ApprovalBadge } from "./approvals/ApprovalBadge.js";
import "./BotRoster.css";

/** Chats listed under a Bot before "Show more". */
export const BOT_CHATS_SHOWN = 5;

export interface BotRosterProps {
  /** The Project whose Bots are listed. */
  projectId?: ProjectId | null;
  /** The Bot whose chat is open. */
  selectedBotId?: BotId;
  /** The chat that is open: a direct chat session of `selectedBotId`. Its row is selected. */
  selectedSessionId?: SessionId;
  /** True when the Project's group chat is open (then no Bot is selected). */
  groupActive?: boolean;
  /**
   * The user clicked a Bot. `latestSessionId` is the Bot's most recent chat, which the click
   * opens; it is missing when the Bot has no chat yet (or the list is not loaded yet).
   */
  onSelectBot?: (botId: BotId, latestSessionId?: SessionId) => void;
  /** The user opened a chat of a Bot: a row under the Bot, or a new chat from its "+". */
  onSelectChat?: (botId: BotId, sessionId: SessionId) => void;
  /** The user opened the Project's group chat. */
  onSelectGroup?: (channelId: string) => void;
  onEditBot?: (botId: BotId) => void;
}

/**
 * The Project's group chat and its Bots, one click each. Under each Bot, its chats (newest
 * first): a click opens one, the Bot's "+" starts a new one.
 */
export function BotRoster(props: BotRosterProps): ReactNode {
  const world = useWorld();
  const bots = world.getBots(props.projectId);
  // The Project's group chat: one channel id on every client (review-3 U24).
  const groupChannelId = canonicalChannelId(PROJECT_WORKSPACE_TOPIC, props.projectId);

  return (
    <div className="bs-root bs-panel bs-roster">
      <SectionHead label="Group chat" />
      <button
        type="button"
        className="bs-nav-item"
        data-action="select-group-chat"
        data-selected={Boolean(props.groupActive)}
        onClick={() => props.onSelectGroup?.(groupChannelId)}
      >
        <div className="bs-nav-left">
          <span className="bs-hash">#</span>
          <span className="bs-bot-name">{PROJECT_WORKSPACE_TOPIC}</span>
        </div>
        {props.projectId && (
          <div className="bs-nav-right">
            <ApprovalBadge project_id={props.projectId} />
          </div>
        )}
      </button>

      <SectionHead label="Bots" />
      {bots.length === 0 && <div className="bs-muted bs-roster-empty">No Bots in this Project yet.</div>}
      {bots.map((bot) => (
        <BotRow
          key={bot.id}
          bot={bot}
          projectId={props.projectId ?? null}
          selected={!props.groupActive && bot.id === props.selectedBotId}
          selectedSessionId={props.selectedSessionId}
          onSelect={(latest) =>
            latest ? props.onSelectBot?.(bot.id, latest) : props.onSelectBot?.(bot.id)
          }
          onSelectChat={(sessionId) =>
            props.onSelectChat ? props.onSelectChat(bot.id, sessionId) : props.onSelectBot?.(bot.id, sessionId)
          }
          onEdit={() => props.onEditBot?.(bot.id)}
        />
      ))}
    </div>
  );
}

function SectionHead({ label }: { label: string }): ReactNode {
  return (
    <div className="bs-section-head">
      <span className="bs-section-label">{label}</span>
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
  projectId: ProjectId | null;
  /** This Bot's chat is open. */
  selected: boolean;
  selectedSessionId?: SessionId;
  onSelect: (latestSessionId?: SessionId) => void;
  onSelectChat: (sessionId: SessionId) => void;
  onEdit: () => void;
}): ReactNode {
  const { bot } = props;
  const client = useSkinClient();
  const { state, activeSessionCount } = useWorld().getBotAggregateState(bot.id);
  const { chats = [], reload } = useBotChats(bot.id, props.projectId);
  const [expanded, setExpanded] = useState(false);
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const subtitle =
    bot.activity && bot.activity !== "idle" ? bot.activity.replace(/_/g, " ") : (bot.role ?? "");

  const openSessionId = props.selected ? props.selectedSessionId : undefined;
  const shown = visibleChats(chats, expanded, openSessionId);
  const chatOpen = shown.some((c) => c.session_id === openSessionId);

  async function newChat(): Promise<void> {
    if (creating) return;
    setCreating(true);
    setError(null);
    try {
      const res = await client.chat_command_run({
        name: "new",
        args: "",
        bot_id: bot.id,
        project_id: props.projectId,
        session_id: null,
      });
      reload();
      props.onSelectChat(res.session_id);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setCreating(false);
    }
  }

  return (
    <div className="bs-bot-group" data-bot-group={bot.id}>
      <div className="bs-row-wrap">
        <button
          type="button"
          className="bs-nav-item bs-bot-card"
          data-bot-id={bot.id}
          data-selected={props.selected && !chatOpen}
          onClick={() => props.onSelect(chats.at(0)?.session_id)}
        >
          <div className="bs-nav-left">
            <StatusDot state={state} />
            <div className="bs-bot-meta">
              <span className="bs-bot-name">{bot.name}</span>
              {subtitle && <span className="bs-bot-sub">{subtitle}</span>}
            </div>
          </div>
          <div className="bs-nav-right">
            <ApprovalBadge bot_id={bot.id} project_id={props.projectId} />
            <span className="bs-count-pill" data-session-count={activeSessionCount}>
              {activeSessionCount}
            </span>
          </div>
        </button>
        <div className="bs-row-actions">
          <button
            type="button"
            className="bs-row-action"
            data-new-chat={bot.id}
            title={`New chat with ${bot.name}`}
            aria-label={`New chat with ${bot.name}`}
            disabled={creating}
            onClick={() => void newChat()}
          >
            <Icon name="plus" />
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
      {error && (
        <div className="bs-chat-error" role="alert">
          {error}
        </div>
      )}
      {shown.length > 0 && (
        <div className="bs-chat-list" role="group" aria-label={`Chats with ${bot.name}`}>
          {shown.map((chat) => (
            <button
              key={chat.session_id}
              type="button"
              className="bs-chat-row"
              data-chat-session-id={chat.session_id}
              data-selected={chat.session_id === openSessionId}
              aria-current={chat.session_id === openSessionId ? "true" : undefined}
              title={chat.title}
              onClick={() => props.onSelectChat(chat.session_id)}
            >
              <span className="bs-chat-title">{chat.title}</span>
            </button>
          ))}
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
