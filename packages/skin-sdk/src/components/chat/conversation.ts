import type {
  BotId,
  ChatMessage,
  ProjectId,
  SessionId,
  SessionToolCallView,
  SessionTurnView,
} from "../../types.js";
import {
  PROJECT_WORKSPACE_TOPIC,
  canonicalChannelId,
  projectWorkspaceChannelId,
} from "../../utils/channels.js";

export type ChatMode = "dm" | "group";

/**
 * `sender_id` of the system message that opens a session started by `/new` of an older host
 * (host `SESSION_DIVIDER_SENDER_ID`). The transcript shows it as a divider.
 */
export const SESSION_DIVIDER_SENDER_ID = "session_divider";

/** `true` for the "New session started" divider of a session that an older `/new` started. */
export function isSessionDivider(message: ChatMessage): boolean {
  return message.sender_kind === "system" && message.sender_id === SESSION_DIVIDER_SENDER_ID;
}

/**
 * A message to show in a conversation (a result of the search). Give a new object each time the
 * user asks for it: the list scrolls one time for each object.
 */
export interface FocusMessage {
  msgId: string;
}

/** How a message sent while the Bot is working is delivered. */
export type ChatDelivery = "queue" | "steer";

/** The conversation a chat pane shows: the direct chat of a Bot, or a group chat channel. */
export interface ChatTarget {
  mode: ChatMode;
  projectId?: ProjectId;
  /** The Bot of a direct chat. Without it, the first Bot of the Project answers. */
  botId?: BotId;
  /** The channel of a group chat, in its canonical form (see `groupChannelId`). */
  channelId: string;
}

const PROJECT_WORKSPACE_CHANNEL = new RegExp(`^proj:[^:]+:${PROJECT_WORKSPACE_TOPIC}$`);

/**
 * The group chat channel: `proj:<project>:workspace` for a Project's group chat.
 * Legacy short names (`workspace`, `group`) resolve against the current Project.
 */
export function groupChannelId(channelId: string, projectId?: ProjectId): string {
  if (projectId && PROJECT_WORKSPACE_CHANNEL.test(channelId)) {
    return projectWorkspaceChannelId(projectId);
  }
  return canonicalChannelId(channelId, projectId);
}

/**
 * The subject of a chat pane: mode, Project and Bot (or channel). A group chat, and a direct
 * chat whose session is not known yet, are keyed by it.
 */
export function paneKey(target: ChatTarget): string {
  const subject = target.mode === "group" ? `#${target.channelId}` : (target.botId ?? "");
  return JSON.stringify([target.mode, target.projectId ?? null, subject]);
}

/** A direct chat whose session is known is keyed by its session: a Bot has several chats. */
export function sessionKey(sessionId: SessionId): string {
  return JSON.stringify(["dm-session", sessionId]);
}

/** The session and transcript of one conversation (one chat with a Bot, or one group channel). */
export interface Conversation {
  sessionId?: SessionId;
  messages: ChatMessage[];
  sending: boolean;
  error: string | null;
  historyStamp?: string;
  historyRevision: number;
  historyError?: string;
  hiddenTurnIds: ReadonlySet<string>;
  deliveredAs: Readonly<Record<string, ChatDelivery>>;
}

export const EMPTY_CONVERSATION: Conversation = {
  messages: [],
  sending: false,
  error: null,
  historyRevision: 0,
  hiddenTurnIds: new Set(),
  deliveredAs: {},
};

/**
 * Stored history first, then the pane's own messages that the history does not hold: a send
 * still in flight, a failed send, or a streamed turn not stored yet.
 */
export function mergeHistory(
  history: ChatMessage[],
  current: ChatMessage[],
  hiddenTurnIds: ReadonlySet<string>,
): ChatMessage[] {
  const ids = new Set(history.map((m) => m.msg_id));
  const storedUser = history.filter((m) => m.sender_kind === "user");
  const rest = current.filter((m) => {
    if (ids.has(m.msg_id) || hiddenTurnIds.has(m.msg_id)) return false;
    if (
      m.msg_id.startsWith("local_") &&
      !m.failed &&
      storedUser.some((h) => h.body === m.body && h.created_at_ms >= m.created_at_ms - 2000)
    ) {
      return false;
    }
    return true;
  });
  return [...history, ...rest];
}

export function turnMessageId(turn: SessionTurnView): string {
  return `turn_${turn.turn_id}`;
}

export interface TurnAuthor {
  id: string;
  name: string;
}

function toolCallsEqual(
  a: SessionToolCallView[] | undefined,
  b: SessionToolCallView[] | undefined,
): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.call_id !== y.call_id ||
      x.summary !== y.summary ||
      x.detail !== y.detail ||
      x.output !== y.output ||
      x.finished_at_ms !== y.finished_at_ms ||
      x.is_error !== y.is_error ||
      x.activity_kind !== y.activity_kind
    ) {
      return false;
    }
  }
  return true;
}

function turnMessage(turn: SessionTurnView, bot: TurnAuthor): ChatMessage {
  const failed = turn.final_state === "failed" || turn.final_state === "cancelled";
  const body =
    turn.assistant_text || (turn.finished ? "" : turn.thinking_text ? "_Thinking…_" : "");
  return {
    msg_id: turnMessageId(turn),
    sender_kind: failed ? "system" : "bot",
    sender_id: bot.id,
    sender_name: failed ? `${bot.name} (${turn.final_state})` : bot.name,
    body,
    created_at_ms: turn.started_at_ms,
    streaming: !turn.finished,
    ...(turn.tool_calls.length > 0 ? { tool_calls: turn.tool_calls } : {}),
  };
}

/** Mirrors the streamed turns of a direct chat session into its transcript. */
export function mirrorTurns(
  messages: ChatMessage[],
  turns: SessionTurnView[],
  hiddenTurnIds: ReadonlySet<string>,
  bot: TurnAuthor,
): ChatMessage[] {
  let next = messages;
  for (const turn of turns) {
    const msg = turnMessage(turn, bot);
    if (hiddenTurnIds.has(msg.msg_id)) continue;
    const index = next.findIndex((m) => m.msg_id === msg.msg_id);
    const shown = next[index];
    if (!shown) {
      next = [...next, msg];
    } else if (
      shown.body !== msg.body ||
      shown.streaming !== msg.streaming ||
      shown.sender_name !== msg.sender_name ||
      !toolCallsEqual(shown.tool_calls, msg.tool_calls)
    ) {
      next = next.map((m, i) => (i === index ? msg : m));
    }
  }
  return next;
}

export type Conversations = Readonly<Record<string, Conversation>>;

export type ConversationAction = { key: string } & (
  /**
   * `/new` opened chat `sessionId` (the conversation of `key`). Its history loads (again: a
   * blank chat that `/new` returned may be shown already).
   */
  | { type: "sessionStarted"; sessionId: SessionId }
  /**
   * The direct chat of `key` (keyed by its pane) now has a session: it moves to `to`, the key
   * of that session. When `to` holds a conversation already, that one stays and loads again.
   */
  | { type: "adopted"; to: string }
  | {
      type: "historyLoaded";
      stamp: string;
      history?: ChatMessage[];
      sessionId?: SessionId | null;
      finishedTurnIds: string[];
    }
  | { type: "historyFailed"; error: string }
  | { type: "turnsStreamed"; turns: SessionTurnView[]; bot: TurnAuthor }
  | {
      type: "sendStarted";
      message: ChatMessage;
      delivery?: ChatDelivery;
      replaces?: string;
    }
  | {
      type: "sendSucceeded";
      localId: string;
      sessionId?: SessionId;
      storedId?: string;
      historyStale?: boolean;
      reply?: ChatMessage | null;
    }
  | { type: "sendFailed"; localId: string; error: string }
  | { type: "errorSet"; error: string | null }
  /** Message `msgId` reached the Bot in another way than the pane first chose. */
  | { type: "deliveredAsSet"; msgId: string; delivery: ChatDelivery }
);

export function conversationsReducer(
  state: Conversations,
  action: ConversationAction,
): Conversations {
  if (action.type === "adopted") {
    const from = state[action.key];
    if (!from || action.to === action.key) return state;
    const next: Record<string, Conversation> = { ...state };
    delete next[action.key];
    const existing = state[action.to];
    next[action.to] = existing
      ? { ...existing, historyRevision: existing.historyRevision + 1 }
      : from;
    return next;
  }
  const conv = state[action.key] ?? EMPTY_CONVERSATION;
  const next = reduceConversation(conv, action);
  return next === conv ? state : { ...state, [action.key]: next };
}

function reduceConversation(
  conv: Conversation,
  action: Exclude<ConversationAction, { type: "adopted" }>,
): Conversation {
  switch (action.type) {
    case "sessionStarted":
      // The other chats keep their conversations; this one's history loads because the
      // revision changes.
      return {
        ...conv,
        sessionId: action.sessionId,
        historyRevision: conv.historyRevision + 1,
      };

    case "historyLoaded": {
      const hiddenTurnIds = new Set([...conv.hiddenTurnIds, ...action.finishedTurnIds]);
      const loaded = {
        ...conv,
        sessionId: conv.sessionId ?? action.sessionId ?? undefined,
        hiddenTurnIds,
        historyStamp: action.stamp,
      };
      if (!Array.isArray(action.history)) return loaded;
      return {
        ...loaded,
        historyError: undefined,
        messages: mergeHistory(action.history, conv.messages, hiddenTurnIds),
      };
    }

    case "historyFailed":
      return { ...conv, historyError: action.error };

    case "turnsStreamed": {
      const messages = mirrorTurns(conv.messages, action.turns, conv.hiddenTurnIds, action.bot);
      return messages === conv.messages ? conv : { ...conv, messages };
    }

    case "sendStarted": {
      const kept = conv.messages.filter((m) => m.msg_id !== action.replaces);
      return {
        ...conv,
        sending: true,
        error: null,
        messages: [...kept, action.message],
        deliveredAs: action.delivery
          ? { ...conv.deliveredAs, [action.message.msg_id]: action.delivery }
          : conv.deliveredAs,
      };
    }

    case "sendSucceeded": {
      const { storedId, reply } = action;
      const messages = storedId
        ? conv.messages.map((m) => (m.msg_id === action.localId ? { ...m, msg_id: storedId } : m))
        : conv.messages;
      return {
        ...conv,
        sending: false,
        sessionId: action.sessionId ?? conv.sessionId,
        messages: reply ? [...messages, reply] : messages,
        historyRevision: conv.historyRevision + (action.historyStale ? 1 : 0),
      };
    }

    case "sendFailed":
      return {
        ...conv,
        sending: false,
        error: action.error,
        messages: conv.messages.map((m) =>
          m.msg_id === action.localId ? { ...m, failed: true } : m,
        ),
      };

    case "errorSet":
      return conv.error === action.error ? conv : { ...conv, error: action.error };

    case "deliveredAsSet":
      return {
        ...conv,
        deliveredAs: { ...conv.deliveredAs, [action.msgId]: action.delivery },
      };
  }
}
