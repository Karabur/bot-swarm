import { useEffect, useState } from "react";
import type { ChatListItem } from "../ipc.js";
import { useSkinClient, useWorld } from "../sdk-context.js";
import type { BotId, ProjectId } from "../types.js";
import { errorMessage } from "../utils/errors.js";
import type { WorldStore } from "../world-store.js";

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
function chatStamp(world: WorldStore, botId: BotId, projectId: ProjectId | null | undefined): string {
  return world
    .getSessions({ botId, kind: "chat" })
    .filter((s) => projectId === undefined || (s.project_id ?? null) === projectId)
    .map((s) => `${s.id}:${s.updated_at_ms}:${s.state}`)
    .join("|");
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
    reload: () => setAttempt((n) => n + 1),
  };
}
