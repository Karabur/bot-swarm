import { useEffect, useRef, useState, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotId, ChatMessage, ProjectId, SessionId } from "../../types.js";
import { PROJECT_WORKSPACE_TOPIC } from "../../utils/channels.js";
import { ChatHeader } from "./ChatHeader.js";
import "./ChatPane.css";
import { channelLabel, chatHeading, targetBotId, workingStatus } from "./chat-status.js";
import { Composer } from "./Composer.js";
import { groupChannelId, type ChatDelivery, type ChatMode, type ChatTarget } from "./conversation.js";
import { EmptyStage } from "./EmptyStage.js";
import { MessageList } from "./MessageList.js";
import { ModelPicker } from "./ModelPicker.js";
import { useChatActions } from "./useChatActions.js";
import { useConversation } from "./useConversation.js";
import { useFollowLatest } from "./useFollowLatest.js";

export type { ChatDelivery, ChatMode } from "./conversation.js";

export interface ChatPaneProps {
  /** `dm`: the direct chat of one Bot. `group`: a group chat channel. Default: `dm`. */
  mode?: ChatMode;
  /** The Bot of the direct chat. Default: the first Bot of the Project. */
  botId?: BotId;
  projectId?: ProjectId | null;
  /**
   * The group chat channel. A short name (`workspace`) means the Project's own channel,
   * `proj:<project>:workspace`. Default: `workspace`.
   */
  channelId?: string;
  /**
   * The chat session to continue. It belongs to the conversation that is open when the prop
   * gets its value. Default: the session of the Bot's stored chat.
   */
  sessionId?: SessionId;
  /** The user started a background Task, from the composer or from a message. */
  onTaskSpawned?: (sessionId: SessionId) => void;
  /** The user asked to see the Task of a "Task Completed" card. */
  onInspectSession?: (sessionId: SessionId) => void;
}

/**
 * A full-height conversation with a Bot, or with all Bots of a Project in a group chat.
 * Enter sends the draft; ⌘Enter runs it as a background Task. The pane keeps a separate
 * session and transcript for each Bot and Project (review-3 U4).
 */
export function ChatPane(props: ChatPaneProps): ReactNode {
  const { mode = "dm", botId } = props;
  const projectId = props.projectId ?? undefined;
  const channelId = groupChannelId(props.channelId ?? PROJECT_WORKSPACE_TOPIC, projectId);
  const target: ChatTarget = { mode, botId, projectId, channelId };

  const world = useWorld();
  const chat = useConversation(target, props.sessionId);
  const actions = useChatActions(target, chat, props.onTaskSpawned);
  const scroll = useFollowLatest(chat.key);
  const { conversation } = chat;
  // The draft stays in the composer when the user opens another conversation.
  const [draft, setDraft] = useState("");
  const [delivery, setDelivery] = useState<ChatDelivery>("queue");
  // The pane element, as state: the popovers (model, message menu) render into it.
  const [pane, setPane] = useState<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

  // The user can type at once in the pane, and in each conversation that opens in it.
  useEffect(() => inputRef.current?.focus(), [chat.key]);

  const group = mode === "group";
  const heading = chatHeading(world, target);
  const working = workingStatus(world, target, conversation);
  // Steering is possible in a DM whose session is running a turn now.
  const steerable = !group && !!conversation.sessionId && working.busy;
  const dmBotId = group ? undefined : targetBotId(world, target);

  /** Sends `body` and shows it at once. `retryOf`: the failed message that it replaces. */
  async function deliver(body: string, how: { steer?: boolean; retryOf?: string } = {}): Promise<void> {
    const sentFrom = chat.key;
    // The user's own message and the reply to it must be in view.
    scroll.follow();
    inputRef.current?.focus();
    const queued = !group && working.busy;
    const accepted = await actions.send(body, {
      delivery: how.steer ? "steer" : queued ? "queue" : undefined,
      replaces: how.retryOf,
    });
    // A message the host refused gives its text back to the composer (review-3 U23), unless
    // the user typed something else or opened another conversation meanwhile.
    if (!accepted && !how.retryOf && chat.isOpen(sentFrom)) {
      setDraft((now) => (now.trim() ? now : body));
    }
  }

  function submit(body: string): void {
    if (!body || conversation.sending) return;
    setDraft("");
    void deliver(body, { steer: steerable && delivery === "steer" });
  }

  /** Sends a failed message again (review-3 U23), as a normal message. */
  function retry(message: ChatMessage): void {
    if (conversation.sending) return;
    // The draft was restored with the same text when the send failed; Retry replaces it.
    if (draft.trim() === message.body) setDraft("");
    void deliver(message.body, { retryOf: message.msg_id });
  }

  function spawnTask(brief: string): void {
    void actions.spawnTask(brief, {
      botId: targetBotId(world, target) ?? "bot_main",
      fallbackTitle: "Background task",
    });
  }

  function spawnDraftAsTask(): void {
    const brief = draft.trim();
    if (!brief) return;
    setDraft("");
    spawnTask(brief);
  }

  function spinOffTask(message: ChatMessage): void {
    void actions.spawnTask(message.body, { botId: botId ?? null, fallbackTitle: "Follow-up task" });
  }

  return (
    <div className="bs-root bs-chat-pane" ref={setPane}>
      <div className="bs-panel bs-chat-shell">
        <ChatHeader target={target} />
        <MessageList
          mode={mode}
          conversation={conversation}
          working={working}
          scroll={scroll}
          container={pane}
          emptyStage={
            <EmptyStage
              name={heading}
              title={group ? `Collaborate in #${channelLabel(target)}` : `Ask ${heading} anything`}
              onSend={submit}
              onSpawnTask={spawnTask}
            />
          }
          onRetry={retry}
          onSpinOff={spinOffTask}
          onInspectSession={props.onInspectSession}
        />
        <Composer
          mode={mode}
          projectId={projectId}
          recipient={group ? channelLabel(target) : heading}
          draft={draft}
          onDraftChange={setDraft}
          inputRef={inputRef}
          steerable={steerable}
          delivery={delivery}
          onDeliveryChange={setDelivery}
          sending={conversation.sending}
          onSend={() => submit(draft.trim())}
          onSpawnTask={spawnDraftAsTask}
          error={conversation.error}
          historyError={conversation.historyError}
          modelPicker={<ModelPicker botId={dmBotId} projectId={projectId} container={pane} />}
        />
      </div>
    </div>
  );
}
