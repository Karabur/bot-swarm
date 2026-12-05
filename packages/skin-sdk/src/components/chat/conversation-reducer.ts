import type { ChatMessage, SessionId, SessionTurnView } from "../../types.js";
import {
  EMPTY_CONVERSATION,
  mergeHistory,
  mirrorTurns,
  type ChatDelivery,
  type Conversation,
  type TurnAuthor,
} from "./conversation.js";

/** Every conversation the pane has opened, by `conversationKey`. */
export type Conversations = Readonly<Record<string, Conversation>>;

/**
 * What can happen to a conversation. Each action names its conversation by `key`, so an
 * answer from the host is filed under the conversation it belongs to, also when the user
 * opened another one meanwhile.
 */
export type ConversationAction = { key: string } & (
  | { type: "sessionSet"; sessionId: SessionId }
  | {
      type: "historyLoaded";
      stamp: string;
      /** Not an array when the host gave nothing; the transcript then stays as it is. */
      history?: ChatMessage[];
      /** The stored session of a direct chat. The conversation continues it. */
      sessionId?: SessionId | null;
      /** The finished streamed turns of the session; the history holds them as messages. */
      finishedTurnIds: string[];
    }
  | { type: "historyFailed"; error: string }
  | { type: "turnsStreamed"; turns: SessionTurnView[]; bot: TurnAuthor }
  | {
      type: "sendStarted";
      message: ChatMessage;
      delivery?: ChatDelivery;
      /** The id of the failed message that this send replaces (Retry). */
      replaces?: string;
    }
  | {
      type: "sendSucceeded";
      localId: string;
      /** Direct chat: the session that took the message. */
      sessionId?: SessionId;
      /** Group chat: the id the host stored the message under. */
      storedId?: string;
      /** The stored history changed (a post to the channel): it is read again. */
      historyStale?: boolean;
      /** The answer of an older host that does not stream. */
      reply?: ChatMessage | null;
    }
  | { type: "sendFailed"; localId: string; error: string }
  | { type: "errorSet"; error: string | null }
);

export function conversationsReducer(
  state: Conversations,
  action: ConversationAction,
): Conversations {
  const conv = state[action.key] ?? EMPTY_CONVERSATION;
  const next = reduce(conv, action);
  return next === conv ? state : { ...state, [action.key]: next };
}

function reduce(conv: Conversation, action: ConversationAction): Conversation {
  switch (action.type) {
    case "sessionSet":
      return conv.sessionId === action.sessionId ? conv : { ...conv, sessionId: action.sessionId };

    case "historyLoaded": {
      // Turns this pane already saw streaming are in the history now; don't show them twice.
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
      // The stored group message replaces the optimistic one. The woken Bots answer in the
      // channel; the pane reads it again when their messages arrive (review-3 U5).
      const messages = storedId
        ? conv.messages.map((m) => (m.msg_id === action.localId ? { ...m, msg_id: storedId } : m))
        : conv.messages;
      return {
        ...conv,
        sending: false,
        sessionId: action.sessionId ?? conv.sessionId,
        // Replies normally stream in as World deltas (see `turnsStreamed`); older hosts may
        // still return `reply`.
        messages: reply ? [...messages, reply] : messages,
        historyRevision: conv.historyRevision + (action.historyStale ? 1 : 0),
      };
    }

    case "sendFailed":
      // Keep the message visible as not sent, with Retry (review-3 U23).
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
  }
}
