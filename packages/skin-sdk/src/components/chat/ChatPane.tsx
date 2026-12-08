import { useEffect, useRef, useState, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotId, ChatMessage, ProjectId, SessionId } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { PROJECT_WORKSPACE_TOPIC } from "../../utils/channels.js";
import "./ChatPane.css";
import { activeBot, channelLabel, chatHeading, targetBotId, workingStatus } from "./chat-status.js";
import { Composer } from "./Composer.js";
import { groupChannelId, type ChatDelivery, type ChatMode, type ChatTarget } from "./conversation.js";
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
 * Enter sends the draft; ⌘Enter runs it as a background Task.
 */
export function ChatPane(props: ChatPaneProps): ReactNode {
  const { mode = "dm", botId } = props;
  const projectId = props.projectId ?? undefined;
  const channelId = groupChannelId(props.channelId ?? PROJECT_WORKSPACE_TOPIC, projectId);
  const target: ChatTarget = { mode, botId, projectId, channelId };

  const world = useWorld();
  const chat = useConversation(target, props.sessionId);
  const actions = useChatActions(target, chat, props.onTaskSpawned);
  const { conversation } = chat;

  const group = mode === "group";
  const heading = chatHeading(world, target);
  const bot = activeBot(world, target);
  const working = workingStatus(world, target, conversation);
  const steerable = !group && !!conversation.sessionId && working.busy;
  const dmBotId = group ? undefined : targetBotId(world, target);
  const lastMsg = conversation.messages.at(-1);
  const scrollSignal = `${conversation.messages.length}:${lastMsg?.msg_id ?? ""}:${lastMsg?.body.length ?? 0}:${working.busy}`;
  const scroll = useFollowLatest(chat.key, scrollSignal);

  const [draft, setDraft] = useState("");
  const [delivery, setDelivery] = useState<ChatDelivery>("queue");
  const paneRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => inputRef.current?.focus(), [chat.key]);

  async function deliver(body: string, how: { steer?: boolean; retryOf?: string } = {}): Promise<void> {
    const sentFrom = chat.key;
    scroll.follow();
    inputRef.current?.focus();
    const queued = !group && working.busy;
    const accepted = await actions.send(body, {
      delivery: how.steer ? "steer" : queued ? "queue" : undefined,
      replaces: how.retryOf,
    });
    if (!accepted && !how.retryOf && chat.isOpen(sentFrom)) {
      setDraft((now) => (now.trim() ? now : body));
    }
  }

  function submit(body: string): void {
    if (!body || conversation.sending) return;
    setDraft("");
    void deliver(body, { steer: steerable && delivery === "steer" });
  }

  function retry(message: ChatMessage): void {
    if (conversation.sending) return;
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

  const botCount = world.getBots(projectId).length;
  const headerRole = group
    ? `${botCount} ${botCount === 1 ? "Bot" : "Bots"} listening`
    : (bot?.role ?? "");

  return (
    <div className="bs-root bs-chat-pane" ref={paneRef}>
      <div className="bs-panel bs-chat-shell">
        <header className="bs-chat-topbar">
          <div className="bs-chat-identity">
            {!group && <StatusDot state={bot?.state ?? "idle"} />}
            <h3 className="bs-chat-heading">{heading}</h3>
            {headerRole && <span className="bs-chat-role">{headerRole}</span>}
          </div>
        </header>
        <MessageList
          mode={mode}
          conversation={conversation}
          working={working}
          scroll={scroll}
          containerRef={paneRef}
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
          modelPicker={<ModelPicker botId={dmBotId} projectId={projectId} containerRef={paneRef} />}
        />
      </div>
    </div>
  );
}

function EmptyStage({
  name,
  title,
  onSend,
  onSpawnTask,
}: {
  name: string;
  title: string;
  onSend: (text: string) => void;
  onSpawnTask: (brief: string) => void;
}): ReactNode {
  const monogram = (name.replace(/^#\s*/, "")[0] ?? "B").toUpperCase();
  return (
    <div className="bs-empty-stage">
      <div className="bs-empty-monogram">{monogram}</div>
      <p className="bs-empty-title">{title}</p>
      <p className="bs-empty-sub">
        Press Enter to chat instantly, or ⌘Enter to spin off a parallel background task.
      </p>
      <div className="bs-starter-row">
        <button
          type="button"
          className="bs-starter-chip"
          onClick={() => onSend("Summarize the current project status and next priorities.")}
        >
          Summarize project status
        </button>
        <button
          type="button"
          className="bs-starter-chip bs-with-icon"
          onClick={() => onSpawnTask("Audit repository health and test coverage")}
        >
          <Icon name="zap" />
          Audit codebase in background task
        </button>
      </div>
    </div>
  );
}
