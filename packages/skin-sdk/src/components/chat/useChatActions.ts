import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { BotId, ChatMessage, SessionId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { localAttachmentOf, uploadOf, type OutgoingImage } from "./attachments.js";
import { targetBotId } from "./chat-status.js";
import type { ChatDelivery, ChatTarget } from "./conversation.js";
import type { OpenConversation } from "./useConversation.js";

export interface SendOptions {
  /**
   * How the message reaches a Bot that is working now. `steer`: the Bot stops its current
   * reply and continues with the message as an instruction. `queue`: the Bot reads it after
   * the current reply. The transcript shows it under the message.
   */
  delivery?: ChatDelivery;
  /** The id of the failed message that this send replaces (Retry, review-3 U23). */
  replaces?: string;
  /** Images attached to the message (direct chat only; not with `steer`). */
  attachments?: OutgoingImage[];
}

export interface TaskOptions {
  /** The Bot that runs the Task. `null`: the Bot of the chat session the Task branches off. */
  botId: BotId | null;
  /** The Task title when the brief starts with an empty line. */
  fallbackTitle: string;
}

export interface ChatActions {
  /**
   * Sends `body` to the open conversation. The message shows at once. Resolves to `false`
   * when the host did not take it; the message then stays in the transcript as not sent.
   */
  send: (body: string, options?: SendOptions) => Promise<boolean>;
  /** Starts a background Task with `brief` as its prompt, in its own worktree. */
  spawnTask: (brief: string, options: TaskOptions) => Promise<void>;
  /**
   * Runs slash command `name` with `args` in the direct chat (it is not sent to the Bot) and
   * applies its result. Resolves to `false` when the host refused it; the error shows.
   */
  runCommand: (name: string, args: string) => Promise<boolean>;
}

/** Makes optimistic message ids unique within one millisecond. */
let localMessageSeq = 0;

function localMessage(body: string, images: OutgoingImage[]): ChatMessage {
  const now = Date.now();
  return {
    msg_id: `local_${now}_${++localMessageSeq}`,
    sender_kind: "user",
    sender_id: "user",
    sender_name: "You",
    body,
    created_at_ms: now,
    ...(images.length > 0 ? { attachments: images.map(localAttachmentOf) } : {}),
  };
}

/** What the user can do in the open conversation: send a message and start a Task. */
export function useChatActions(
  target: ChatTarget,
  chat: OpenConversation,
  onTaskSpawned?: (sessionId: SessionId) => void,
): ChatActions {
  const client = useSkinClient();
  const world = useWorld();
  // The answer of the host belongs to the conversation the request came from, even if the
  // user switches Bot or Project before it arrives: every `dispatch` below names this `key`.
  const { key, paneKey, conversation, dispatch } = chat;
  const project_id = target.projectId ?? null;

  async function send(body: string, options: SendOptions = {}): Promise<boolean> {
    const images = options.attachments ?? [];
    const message = localMessage(body, images);
    const localId = message.msg_id;
    dispatch({
      type: "sendStarted",
      key,
      message,
      delivery: options.delivery,
      replaces: options.replaces,
    });
    try {
      if (options.delivery === "steer" && conversation.sessionId) {
        await client.session_steer({ session_id: conversation.sessionId, instruction: body });
        dispatch({ type: "sendSucceeded", key, localId });
      } else if (target.mode === "group") {
        const res = await client.group_chat_post({ channel_id: target.channelId, project_id, body });
        dispatch({ type: "sendSucceeded", key, localId, storedId: res?.msg_id, historyStale: true });
      } else {
        const res = await client.chat_send_message({
          bot_id: targetBotId(world, target) ?? "bot_main",
          project_id,
          session_id: conversation.sessionId ?? null,
          body,
          ...(images.length > 0 ? { attachments: images.map(uploadOf) } : {}),
        });
        dispatch({ type: "sendSucceeded", key, localId, sessionId: res.session_id, reply: res.reply });
      }
      return true;
    } catch (err) {
      dispatch({ type: "sendFailed", key, localId, error: errorMessage(err) });
      return false;
    }
  }

  async function spawnTask(brief: string, options: TaskOptions): Promise<void> {
    dispatch({ type: "errorSet", key, error: null });
    try {
      const res = await client.session_spawn_task({
        bot_id: options.botId,
        project_id,
        origin_session_id: conversation.sessionId ?? null,
        title: brief.split("\n")[0].slice(0, 64) || options.fallbackTitle,
        distilled_brief: brief,
        isolate_worktree: true,
      });
      onTaskSpawned?.(res.session_id);
    } catch (err) {
      dispatch({ type: "errorSet", key, error: errorMessage(err) });
    }
  }

  async function runCommand(name: string, args: string): Promise<boolean> {
    dispatch({ type: "errorSet", key, error: null });
    try {
      const res = await client.chat_command_run({
        name,
        args,
        bot_id: targetBotId(world, target) ?? "bot_main",
        project_id,
        session_id: conversation.sessionId ?? null,
      });
      // `/new`: the pane opens the new chat of this Bot; the old chat stays as it is.
      if (res?.kind === "new_session") chat.openSession(paneKey, res.session_id);
      return true;
    } catch (err) {
      dispatch({ type: "errorSet", key, error: errorMessage(err) });
      return false;
    }
  }

  return { send, spawnTask, runCommand };
}
