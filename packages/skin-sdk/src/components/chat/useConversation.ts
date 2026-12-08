import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useReducer,
  useRef,
  useState,
  type Dispatch,
} from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { BotId, ChatMessage, SessionId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import type { WorldStore } from "../../world-store.js";
import { activeBot, targetBotId } from "./chat-status.js";
import {
  EMPTY_CONVERSATION,
  conversationKey,
  conversationsReducer,
  turnMessageId,
  type ChatTarget,
  type Conversation,
  type ConversationAction,
} from "./conversation.js";

export interface OpenConversation {
  key: string;
  conversation: Conversation;
  dispatch: Dispatch<ConversationAction>;
  isOpen: (key: string) => boolean;
}

interface StoredHistory {
  messages?: ChatMessage[];
  sessionId?: SessionId | null;
}

async function fetchHistory(
  client: SkinSdkClient,
  target: ChatTarget,
  botId: BotId | undefined,
  sessionId: SessionId | undefined,
): Promise<StoredHistory> {
  const project_id = target.projectId ?? null;
  if (target.mode === "group") {
    return { messages: await client.group_chat_history({ channel_id: target.channelId, project_id }) };
  }
  const res = await client.chat_history({
    bot_id: botId,
    project_id,
    session_id: sessionId ?? null,
  });
  return { messages: res?.messages, sessionId: res?.session_id };
}

function finishedTurnIds(world: WorldStore, sessionId: SessionId | null | undefined): string[] {
  if (!sessionId) return [];
  return world
    .getSessionTurns(sessionId)
    .filter((turn) => turn.finished)
    .map(turnMessageId);
}

/**
 * The conversation that `target` names, with its session and transcript. Keeps one
 * conversation per Bot and Project, loads stored history, and mirrors streamed replies.
 */
export function useConversation(target: ChatTarget, sessionId?: SessionId): OpenConversation {
  const client = useSkinClient();
  const world = useWorld();
  const [conversations, dispatch] = useReducer(conversationsReducer, {});
  const key = conversationKey(target);
  const conversation = conversations[key] ?? EMPTY_CONVERSATION;

  // A new `sessionId` belongs to the conversation that is open now, before history loads.
  const [givenSessionId, setGivenSessionId] = useState<SessionId>();
  if (sessionId !== givenSessionId) {
    setGivenSessionId(sessionId);
    if (sessionId) dispatch({ type: "sessionSet", key, sessionId });
  }

  // Track latest key/conversations for async callbacks.
  const latest = useRef({ key, conversations });
  latest.current = { key, conversations };

  const botId = targetBotId(world, target);
  const newestGroupFlow =
    target.mode === "group"
      ? world.getRecentFlows({ kind: "group_message", entityId: target.channelId, limit: 1 }).at(0)
      : undefined;
  const historyStamp = `${conversation.historyRevision}:${newestGroupFlow?.id ?? ""}`;

  useEffect(() => {
    if (conversation.historyStamp === historyStamp) return;
    if (target.mode === "dm" && !botId) return;
    let cancelled = false;
    fetchHistory(client, target, botId, conversation.sessionId).then(
      (stored) => {
        if (cancelled) return;
        const session = latest.current.conversations[key]?.sessionId ?? stored.sessionId;
        dispatch({
          type: "historyLoaded",
          key,
          stamp: historyStamp,
          history: stored.messages,
          sessionId: stored.sessionId,
          finishedTurnIds: finishedTurnIds(world, session),
        });
      },
      (err: unknown) => {
        if (!cancelled) dispatch({ type: "historyFailed", key, error: errorMessage(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, key, botId, historyStamp]);

  const worldVersion = world.getVersion();
  useEffect(() => {
    if (target.mode !== "dm" || !conversation.sessionId) return;
    const turns = world.getSessionTurns(conversation.sessionId);
    if (turns.length === 0) return;
    const bot = {
      id: target.botId ?? "bot",
      name: activeBot(world, target)?.name ?? target.botId ?? "Bot",
    };
    dispatch({ type: "turnsStreamed", key, turns, bot });
  }, [worldVersion, key, conversation.sessionId, conversation.hiddenTurnIds]);

  useLayoutEffect(() => dispatch({ type: "errorSet", key, error: null }), [key]);

  const isOpen = useCallback((asked: string): boolean => latest.current.key === asked, []);

  return { key, conversation, dispatch, isOpen };
}
