import { useEffect, useState } from "react";
import type { ChatCommandSpec } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { BotId, ProjectId, SessionId } from "../../types.js";
import type { ChatMode } from "./conversation.js";

const NO_COMMANDS: ChatCommandSpec[] = [];

/**
 * The slash commands the host offers in this chat (`chat_commands_list`). Empty while they
 * load, when the host has none for the chat (a group chat), or when the host is older and
 * does not know the command: then no `/` popup opens and every message is sent as it is.
 */
export function useChatCommands(
  mode: ChatMode,
  botId: BotId | undefined,
  projectId: ProjectId | undefined,
  sessionId: SessionId | undefined,
): ChatCommandSpec[] {
  const client = useSkinClient();
  const [commands, setCommands] = useState<ChatCommandSpec[]>(NO_COMMANDS);

  useEffect(() => {
    let cancelled = false;
    client
      .chat_commands_list({
        context: mode === "group" ? "group" : "direct",
        bot_id: botId ?? null,
        project_id: projectId ?? null,
        session_id: sessionId ?? null,
      })
      .then(
        (list) => {
          if (!cancelled) setCommands(Array.isArray(list) ? list : NO_COMMANDS);
        },
        () => {
          if (!cancelled) setCommands(NO_COMMANDS);
        },
      );
    return () => {
      cancelled = true;
    };
  }, [client, mode, botId, projectId, sessionId]);

  return commands;
}
