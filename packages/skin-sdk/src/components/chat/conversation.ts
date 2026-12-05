import type { BotId, ChatMessage, ProjectId, SessionId, SessionTurnView } from "../../types.js";
import {
  PROJECT_WORKSPACE_TOPIC,
  canonicalChannelId,
  projectWorkspaceChannelId,
} from "../../utils/channels.js";

export type ChatMode = "dm" | "group";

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
 * The group chat channel: `proj:<project>:workspace` for a Project's group chat (review-3
 * U24). A legacy short name (`workspace`, `group`) is resolved with the current Project. The
 * group chat of another Project follows the switch to the current Project's.
 */
export function groupChannelId(channelId: string, projectId?: ProjectId): string {
  if (projectId && PROJECT_WORKSPACE_CHANNEL.test(channelId)) {
    return projectWorkspaceChannelId(projectId);
  }
  return canonicalChannelId(channelId, projectId);
}

/**
 * Conversations are keyed by mode, Project and Bot (or channel). Switching Bot or Project
 * swaps the session and transcript, so Bot A's messages never show or send under Bot B
 * (review-3 U4).
 */
export function conversationKey(target: ChatTarget): string {
  const subject = target.mode === "group" ? `#${target.channelId}` : (target.botId ?? "");
  return JSON.stringify([target.mode, target.projectId ?? null, subject]);
}

/** The session and transcript of one conversation (one Bot DM or one group channel). */
export interface Conversation {
  sessionId?: SessionId;
  messages: ChatMessage[];
  /** A message of this conversation is on its way to the host. */
  sending: boolean;
  /** Why the last send or Task spin-off failed. */
  error: string | null;
  /**
   * Which stored history the transcript holds: the stamp of the last load (see
   * `useConversation`). `undefined`: the history is not loaded.
   */
  historyStamp?: string;
  /** Raised when the stored history must be read again (the user posted to the channel). */
  historyRevision: number;
  historyError?: string;
  /** Streamed turns that the loaded history already holds as stored messages. */
  hiddenTurnIds: ReadonlySet<string>;
  /** How each message sent while the Bot was working was delivered, by message id. */
  deliveredAs: Readonly<Record<string, ChatDelivery>>;
}

/** A conversation that nobody opened yet. */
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
 * still in flight, a failed send, or a streamed turn not stored yet. An optimistic message
 * that the host stored meanwhile (same text, stored no earlier than 2 s before it was sent)
 * is dropped.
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

/** The id of the transcript message that shows a streamed turn. */
export function turnMessageId(turn: SessionTurnView): string {
  return `turn_${turn.turn_id}`;
}

/** Who a streamed turn is shown as. */
export interface TurnAuthor {
  id: string;
  name: string;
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
  };
}

/**
 * Mirrors the streamed turns of a direct chat session into its transcript: a new turn goes to
 * the end, a turn the transcript has is updated in place. Returns `messages` itself when
 * nothing changed.
 */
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
      shown.sender_name !== msg.sender_name
    ) {
      next = next.map((m, i) => (i === index ? msg : m));
    }
  }
  return next;
}
