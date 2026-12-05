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
  turnMessageId,
  type ChatTarget,
  type Conversation,
} from "./conversation.js";
import { conversationsReducer, type ConversationAction } from "./conversation-reducer.js";
import { useIsMounted } from "../../hooks/useIsMounted.js";

export interface OpenConversation {
  /** Names the conversation on screen (see `conversationKey`). */
  key: string;
  conversation: Conversation;
  /** Changes a conversation. Does nothing after the pane left the page. */
  dispatch: Dispatch<ConversationAction>;
  /**
   * Whether `key` is the conversation on screen now. For code that waited for the host; it
   * is `false` after the pane left the page.
   */
  isOpen: (key: string) => boolean;
}

interface StoredHistory {
  messages?: ChatMessage[];
  sessionId?: SessionId | null;
}

/**
 * Reads the stored transcript of a conversation (review-3 U5): a Bot's direct chat (which
 * also names the session to continue after a restart) or a group channel with the Bots'
 * answers.
 */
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
 * The conversation that `target` names, with its session and transcript. The pane keeps one
 * conversation per Bot and Project (review-3 U4): another `target` shows another transcript,
 * and the first one is there again when the user comes back.
 *
 * The hook loads the stored history of each conversation and mirrors the reply that the Bot
 * streams into the transcript. `sessionId` names the session of the conversation that is
 * open when it gets its value.
 */
export function useConversation(target: ChatTarget, sessionId?: SessionId): OpenConversation {
  const client = useSkinClient();
  const world = useWorld();
  const isMounted = useIsMounted();
  const [conversations, dispatchNow] = useReducer(conversationsReducer, {});
  const key = conversationKey(target);
  const conversation = conversations[key] ?? EMPTY_CONVERSATION;

  const dispatch = useCallback(
    (action: ConversationAction): void => {
      if (isMounted()) dispatchNow(action);
    },
    [isMounted],
  );

  // A new `sessionId` belongs to the conversation that is open now. It is set during the
  // render, so the first history request of the conversation already asks for that session.
  // A later change of Bot alone does not carry the session over to the other Bot.
  const [givenSessionId, setGivenSessionId] = useState<SessionId>();
  if (sessionId !== givenSessionId) {
    setGivenSessionId(sessionId);
    if (sessionId) dispatchNow({ type: "sessionSet", key, sessionId });
  }

  // What is on screen now, for the answers of the host that arrive later.
  const latest = useRef({ key, conversations });
  useLayoutEffect(() => {
    latest.current = { key, conversations };
  });

  // The stored history is read once per conversation, and again when it changed: after the
  // user's own post to the channel, and when the host reports a new message in the channel
  // (a Bot's answer). The stamp names the state of the history that the transcript holds.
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
        // A send can have started the session while the request was in flight.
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
    // `key` stands for `target`. A failed load is tried again when the conversation opens
    // the next time, not in a loop.
  }, [client, key, botId, historyStamp]);

  // Mirrors the streamed turns of the open direct chat into its transcript.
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

  // A conversation opens without the error of its last visit. The failed message is still
  // in its transcript, with Retry.
  useLayoutEffect(() => dispatch({ type: "errorSet", key, error: null }), [key]);

  const isOpen = useCallback(
    (asked: string): boolean => isMounted() && latest.current.key === asked,
    [isMounted],
  );

  return { key, conversation, dispatch, isOpen };
}
