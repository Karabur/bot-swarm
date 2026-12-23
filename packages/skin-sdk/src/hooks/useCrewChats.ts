import { useEffect, useRef, useState } from "react";
import type { ChatListItem } from "../ipc.js";
import { useSkinClient, useWorld } from "../sdk-context.js";
import type { BotId } from "../types.js";
import { chatStamp, onBotChatsChanged } from "./useBotChats.js";

/**
 * The direct chats of every Bot, in all Projects and outside, newest activity first. The list
 * of a Bot loads again when one of its chats changes in the World, and after
 * `notifyBotChatsChanged`. Call it one time in a skin and pass the result down.
 */
export function useCrewChats(): ReadonlyMap<BotId, ChatListItem[]> {
  const client = useSkinClient();
  const world = useWorld();
  const [lists, setLists] = useState<ReadonlyMap<BotId, ChatListItem[]>>(new Map());
  const stamps = useRef(new Map<BotId, string>());
  const loads = useRef(new Map<BotId, number>());

  const load = (botId: BotId): void => {
    const turn = (loads.current.get(botId) ?? 0) + 1;
    loads.current.set(botId, turn);
    client.chat_list({ bot_id: botId, all_projects: true }).then(
      (chats) => {
        // An older answer must not replace a newer one.
        if (loads.current.get(botId) !== turn) return;
        setLists((prev) => new Map(prev).set(botId, Array.isArray(chats) ? chats : []));
      },
      // The last list stays; the next change of a chat loads it again.
      () => {},
    );
  };
  const loadRef = useRef(load);
  loadRef.current = load;

  const botIds = world.getBots().map((bot) => bot.id);
  useEffect(() => {
    for (const botId of botIds) {
      const stamp = chatStamp(world, botId, undefined);
      if (stamps.current.get(botId) === stamp) continue;
      stamps.current.set(botId, stamp);
      load(botId);
    }
  });

  const idKey = botIds.join("|");
  useEffect(() => {
    const stops = botIds.map((id) => onBotChatsChanged(client, id, () => loadRef.current(id)));
    return () => stops.forEach((stop) => stop());
  }, [client, idKey]);

  return lists;
}
