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
  conversationsReducer,
  paneKey,
  sessionKey,
  turnMessageId,
  type ChatTarget,
  type Conversation,
  type ConversationAction,
} from "./conversation.js";

export interface OpenConversation {
  /** The open conversation: a chat session, or a pane subject before its session is known. */
  key: string;
  /**
   * Changes when the pane shows another conversation, not when a new chat gets its session
   * (and its `key`). Scrolling and focus follow it.
   */
  viewKey: string;
  /** The pane's subject (mode, Project, Bot or channel); it stays when the pane opens another chat. */
  paneKey: string;
  conversation: Conversation;
  dispatch: Dispatch<ConversationAction>;
  /** `true` while conversation `key` is the open one. */
  isOpen: (key: string) => boolean;
  /** `true` while the pane shows subject `paneKey` (any chat of that Bot). */
  isPaneOpen: (paneKey: string) => boolean;
  /** Opens chat `sessionId` in the pane subject `paneKey` (`/new`). */
  openSession: (paneKey: string, sessionId: SessionId) => void;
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
 * The conversation that `target` names, with its session and transcript, loads stored history
 * and mirrors streamed replies.
 *
 * A Bot has several chats, so a direct chat is keyed by its session. The pane remembers which
 * chat it shows for each Bot and Project. `sessionId` opens that chat for the Bot that is open
 * when the prop gets its value. Before a Bot's chat is known, the pane asks the host for the
 * Bot's latest chat (or starts one with the first message); once known, the chat is reported
 * with `onSessionChange`.
 */
export function useConversation(
  target: ChatTarget,
  sessionId?: SessionId,
  onSessionChange?: (sessionId: SessionId) => void,
): OpenConversation {
  const client = useSkinClient();
  const world = useWorld();
  const [conversations, dispatch] = useReducer(conversationsReducer, {});
  const pane = paneKey(target);
  const dm = target.mode === "dm";

  // The chat shown for each pane subject. A new `sessionId` belongs to the subject open now.
  const [shown, setShown] = useState<Readonly<Record<string, SessionId>>>(() =>
    dm && sessionId ? { [pane]: sessionId } : {},
  );
  const [givenSessionId, setGivenSessionId] = useState(sessionId);
  if (sessionId !== givenSessionId) {
    setGivenSessionId(sessionId);
    if (dm && sessionId && shown[pane] !== sessionId) setShown({ ...shown, [pane]: sessionId });
  }

  const openSessionId = dm ? shown[pane] : undefined;
  const key = openSessionId ? sessionKey(openSessionId) : pane;
  const stored = conversations[key] ?? EMPTY_CONVERSATION;
  const conversation =
    openSessionId && stored.sessionId !== openSessionId
      ? { ...stored, sessionId: openSessionId }
      : stored;

  // The view stays the same when a new chat gets its session and moves to the session's key.
  const adopted = useRef<{ from: string; to: string } | null>(null);
  const [view, setView] = useState({ key, id: key });
  if (view.key !== key) {
    const sameChat = adopted.current?.from === view.key && adopted.current.to === key;
    setView({ key, id: sameChat ? view.id : key });
  }

  // Track latest keys/conversations for async callbacks.
  const latest = useRef({ key, pane, conversations });
  latest.current = { key, pane, conversations };

  const botId = targetBotId(world, target);
  const newestGroupFlow =
    target.mode === "group"
      ? world.getRecentFlows({ kind: "group_message", entityId: target.channelId, limit: 1 }).at(0)
      : undefined;
  const historyStamp = `${conversation.historyRevision}:${newestGroupFlow?.id ?? ""}`;

  useEffect(() => {
    if (conversation.historyStamp === historyStamp) return;
    if (dm && !botId) return;
    let cancelled = false;
    fetchHistory(client, target, botId, conversation.sessionId).then(
      (history) => {
        if (cancelled) return;
        const session =
          latest.current.conversations[key]?.sessionId ?? openSessionId ?? history.sessionId;
        dispatch({
          type: "historyLoaded",
          key,
          stamp: historyStamp,
          history: history.messages,
          sessionId: history.sessionId,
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

  // A chat that got its session (from its history, or from its first message) moves to the
  // key of that session; the pane shows that chat for this Bot from now on. Not while a
  // message is on its way: its answer is filed under the current key.
  useEffect(() => {
    if (!dm || openSessionId || !conversation.sessionId || conversation.sending) return;
    const resolved = conversation.sessionId;
    adopted.current = { from: key, to: sessionKey(resolved) };
    dispatch({ type: "adopted", key, to: sessionKey(resolved) });
    setShown((now) => ({ ...now, [pane]: resolved }));
  }, [key, conversation.sessionId, conversation.sending]);

  // Tell the skin which chat the pane shows, so its sidebar can mark it.
  const reported = useRef<SessionId | undefined>(undefined);
  useEffect(() => {
    if (!openSessionId || reported.current === openSessionId) return;
    reported.current = openSessionId;
    if (openSessionId !== sessionId) onSessionChange?.(openSessionId);
  }, [openSessionId]);

  const worldVersion = world.getVersion();
  useEffect(() => {
    if (!dm || !conversation.sessionId) return;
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
  const isPaneOpen = useCallback((asked: string): boolean => latest.current.pane === asked, []);
  const openSession = useCallback((subject: string, opened: SessionId): void => {
    dispatch({ type: "sessionStarted", key: sessionKey(opened), sessionId: opened });
    setShown((now) => ({ ...now, [subject]: opened }));
  }, []);

  return {
    key,
    viewKey: view.id,
    paneKey: pane,
    conversation,
    dispatch,
    isOpen,
    isPaneOpen,
    openSession,
  };
}
