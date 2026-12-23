import { useState, type ReactNode } from "react";
import { notifyBotChatsChanged } from "../hooks/useBotChats.js";
import type { ChatListItem } from "../ipc.js";
import { useSkinClient, useWorld } from "../sdk-context.js";
import type { BotId, ProjectId, SessionId } from "../types.js";
import { Icon } from "../ui/Icon.js";
import { errorMessage } from "../utils/errors.js";
import { startProjectChat } from "./projects/ChatStartPicker.js";
import "./BotRoster.css";

/** A chat in one of these states works or waits: it cannot be finished until it stops. */
const BUSY_STATES = new Set(["queued", "thinking", "acting", "waiting_input", "waiting_subagents"]);

/** Chats listed under a subgroup before "Show more". */
export const BOT_CHATS_SHOWN = 5;

/**
 * The chats a subgroup shows: the first `BOT_CHATS_SHOWN`, or all when `expanded`. The open
 * chat is always shown, also when it is older.
 */
export function visibleChats(
  chats: ChatListItem[],
  expanded: boolean,
  openSessionId: SessionId | undefined,
): ChatListItem[] {
  if (expanded || chats.length <= BOT_CHATS_SHOWN) return chats;
  const shown = chats.slice(0, BOT_CHATS_SHOWN);
  const open = chats.find((c) => c.session_id === openSessionId);
  return open && !shown.includes(open) ? [...shown, open] : shown;
}

export interface ChatSessionRowProps {
  chat: ChatListItem;
  finished: boolean;
  open: boolean;
  /** True for level-3 rows indented under a subgroup (Project -> Bot or Bot -> Project). */
  nested?: boolean;
  /** Optional leading icon (e.g. Project icon on rows in the Completed group). */
  icon?: ReactNode;
  titleTooltip?: string;
  onSelect: () => void;
  onFinish?: () => void;
}

/** One direct chat row in the sidebar, with an optional hover/focus Finish button. */
export function ChatSessionRow(props: ChatSessionRowProps): ReactNode {
  const { chat, finished, open, nested } = props;
  const world = useWorld();
  const busy = BUSY_STATES.has(world.getSession(chat.session_id)?.state ?? "");
  return (
    <div className="bs-chat-row-wrap">
      <button
        type="button"
        className={nested ? "bs-chat-row bs-chat-row-nested" : "bs-chat-row"}
        data-chat-session-id={chat.session_id}
        data-chat-project-id={chat.project_id ?? ""}
        data-chat-finished={finished}
        data-selected={open}
        aria-current={open ? "true" : undefined}
        title={props.titleTooltip ?? chat.title}
        onClick={props.onSelect}
      >
        {props.icon}
        <span className="bs-chat-title">{chat.title}</span>
      </button>
      {!finished && props.onFinish && (
        <button
          type="button"
          className="bs-row-action bs-chat-row-action"
          data-finish-chat={chat.session_id}
          disabled={busy}
          title={busy ? "Stop the work in this chat to finish it" : "Finish chat"}
          aria-label={`Finish chat: ${chat.title}`}
          onClick={props.onFinish}
        >
          <Icon name="circle-check" />
        </button>
      )}
    </div>
  );
}

export interface ChatSessionGroupProps {
  botId: BotId;
  projectId: ProjectId | null;
  /** Unfinished direct chats for `(botId, projectId)`, newest activity first. */
  chats: ChatListItem[];
  /** Currently open session when `botId` is the selected Bot. */
  openSessionId?: SessionId;
  icon: ReactNode;
  label: string;
  headerTitle?: string;
  groupLabel: string;
  newChatLabel: string;
  right?: ReactNode;
  groupAttrs?: Record<string, string>;
  headerAttrs?: Record<string, string>;
  newChatAttrs?: Record<string, string>;
  onSelectChat: (sessionId: SessionId) => void;
}

/**
 * Shared level-2 subgroup of direct chats for a `(Bot, Project)` pair: used both as
 * `Project -> Bot -> Session` (in `ProjectList`) and `Bot -> Project -> Session` (in
 * `BotRoster`). Clicking the subgroup row opens its most recent active chat; its "new chat"
 * button immediately starts a new chat for that exact `(Bot, Project)` pair.
 */
export function ChatSessionGroup(props: ChatSessionGroupProps): ReactNode {
  const client = useSkinClient();
  const [expanded, setExpanded] = useState(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const shown = visibleChats(props.chats, expanded, props.openSessionId);

  function openLatest(): void {
    const latest = props.chats.at(0);
    if (latest) props.onSelectChat(latest.session_id);
  }

  async function startNew(): Promise<void> {
    if (starting) return;
    setStarting(true);
    setError(null);
    try {
      const sessionId = await startProjectChat(client, props.botId, props.projectId, false);
      props.onSelectChat(sessionId);
    } catch (err) {
      setError(`Cannot start a new chat: ${errorMessage(err)}`);
    } finally {
      setStarting(false);
    }
  }

  function finish(chat: ChatListItem): void {
    setError(null);
    client.chat_finish({ session_id: chat.session_id }).then(
      () => notifyBotChatsChanged(client, props.botId),
      (err: unknown) => setError(`Cannot finish the chat: ${errorMessage(err)}`),
    );
  }

  return (
    <div className="bs-sub-group" {...props.groupAttrs}>
      <div className="bs-sub-row-wrap">
        <button
          type="button"
          className="bs-chat-row bs-sub-row"
          title={props.headerTitle ?? props.label}
          onClick={openLatest}
          {...props.headerAttrs}
        >
          {props.icon}
          <span className="bs-chat-title bs-sub-title">{props.label}</span>
          {props.right && <span className="bs-nav-right">{props.right}</span>}
        </button>
        <button
          type="button"
          className="bs-row-action bs-sub-row-action"
          disabled={starting}
          title={props.newChatLabel}
          aria-label={props.newChatLabel}
          onClick={() => void startNew()}
          {...props.newChatAttrs}
        >
          <Icon name="message-square-plus" />
        </button>
      </div>
      <div className="bs-sub-chat-list" role="group" aria-label={props.groupLabel}>
        {shown.map((chat) => (
          <ChatSessionRow
            key={chat.session_id}
            chat={chat}
            finished={false}
            open={chat.session_id === props.openSessionId}
            nested
            onSelect={() => props.onSelectChat(chat.session_id)}
            onFinish={() => finish(chat)}
          />
        ))}
        {props.chats.length > BOT_CHATS_SHOWN && (
          <button
            type="button"
            className="bs-chat-row bs-chat-row-nested bs-chat-more-nested"
            data-action="toggle-more-chats"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            {expanded ? "Show less" : "Show more"}
          </button>
        )}
      </div>
      {error && (
        <div className="bs-chat-error bs-chat-error-nested" role="alert">
          {error}
        </div>
      )}
    </div>
  );
}
