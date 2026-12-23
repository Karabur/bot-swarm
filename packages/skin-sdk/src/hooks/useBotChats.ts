import { useEffect, useState } from "react";
import type { ChatListItem, SkinSdkClient } from "../ipc.js";
import { useSkinClient, useWorld } from "../sdk-context.js";
import type { BotId, ProjectId } from "../types.js";
import { errorMessage } from "../utils/errors.js";
import type { WorldStore } from "../world-store.js";

const listenersByClient = new WeakMap<SkinSdkClient, Map<BotId, Set<() => void>>>();

/** Calls `listener` after `notifyBotChatsChanged` for the Bot. Returns the way to stop. */
export function onBotChatsChanged(client: SkinSdkClient, botId: BotId, listener: () => void): () => void {
  let byBot = listenersByClient.get(client);
  if (!byBot) {
    byBot = new Map();
    listenersByClient.set(client, byBot);
  }
  const set = byBot.get(botId) ?? new Set();
  byBot.set(botId, set);
  set.add(listener);
  return () => {
    set.delete(listener);
    if (set.size === 0 && byBot.get(botId) === set) byBot.delete(botId);
  };
}

/** Tells every list of the Bot's chats on `client` to load again, after a start or a finish. */
export function notifyBotChatsChanged(client: SkinSdkClient, botId: BotId): void {
  const listeners = listenersByClient.get(client)?.get(botId);
  if (!listeners) return;
  for (const listener of listeners) listener();
}

export interface BotChats {
  /** The Bot's direct chats, newest activity first. `undefined` until the first load ends. */
  chats: ChatListItem[] | undefined;
  /** The message of a failed load, or `null`. */
  error: string | null;
  /** Loads the list again. The current list stays in place until the new one arrives. */
  reload: () => void;
}

/**
 * A stamp of the Bot's chat sessions in the World. It changes when a chat of the Bot starts,
 * starts or ends a turn, or gets its first message: then the list loads again.
 */
export function chatStamp(world: WorldStore, botId: BotId, projectId: ProjectId | null | undefined): string {
  const sessions = world
    .getSessions({ botId, kind: "chat" })
    .filter((s) => projectId === undefined || (s.project_id ?? null) === projectId)
    .map((s) => `${s.id}:${s.updated_at_ms}:${s.state}`)
    .join("|");
  if (projectId !== undefined) return sessions;
  const projects = world
    .getProjects()
    .map((p) => p.id)
    .join(",");
  return `${sessions}#${projects}`;
}

/**
 * The direct chats of `botId`, newest activity first, from the host's `chat_list`: in
 * `projectId`, outside any Project (`null`), or in every Project and outside (`undefined`).
 * Each chat is named by its first message and says its Project. The list stays current: it
 * loads again when one of the Bot's chats changes in the World.
 *
 *   const { chats } = useBotChats(bot.id);
 *   chats?.map((chat) => <button key={chat.session_id}>{chat.title}</button>);
 */
export function useBotChats(botId: BotId | undefined, projectId?: ProjectId | null): BotChats {
  const client = useSkinClient();
  const world = useWorld();
  const subject = botId ? JSON.stringify([botId, projectId === undefined ? "*" : projectId]) : "";
  const stamp = botId ? chatStamp(world, botId, projectId) : "";
  const [attempt, setAttempt] = useState(0);
  const [state, setState] = useState<{
    subject: string;
    chats?: ChatListItem[];
    error: string | null;
  }>({ subject, error: null });

  useEffect(() => {
    if (!botId) return;
    return onBotChatsChanged(client, botId, () => setAttempt((n) => n + 1));
  }, [client, botId]);

  useEffect(() => {
    if (!botId) return;
    let cancelled = false;
    const args =
      projectId === undefined
        ? { bot_id: botId, all_projects: true }
        : { bot_id: botId, project_id: projectId };
    client.chat_list(args).then(
      (chats) => {
        if (!cancelled) setState({ subject, chats: Array.isArray(chats) ? chats : [], error: null });
      },
      (err: unknown) => {
        if (cancelled) return;
        setState((prev) => ({
          subject,
          chats: prev.subject === subject ? prev.chats : undefined,
          error: errorMessage(err),
        }));
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, subject, stamp, attempt]);

  // Another Bot or Project: never show the previous subject's chats.
  const current = state.subject === subject;
  return {
    chats: current ? state.chats : undefined,
    error: current ? state.error : null,
    reload: () => {
      if (botId) notifyBotChatsChanged(client, botId);
      else setAttempt((n) => n + 1);
    },
  };
}
