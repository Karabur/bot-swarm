import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useBotChats } from "../../hooks/useBotChats.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  BotId,
  ChatMessage,
  ProjectId,
  ResolvedProjectFile,
  SelectedProjectFile,
  SessionId,
} from "../../types.js";
import { BotFace, EveryoneFace } from "../../ui/BotFace.js";
import { Icon } from "../../ui/Icon.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { PROJECT_WORKSPACE_TOPIC } from "../../utils/channels.js";
import { errorMessage } from "../../utils/errors.js";
import { outgoingFromAttachment, outgoingImage, revokeObjectUrl, type OutgoingImage } from "./attachments.js";
import "./ChatPane.css";
import { activeBot, channelLabel, chatHeading, targetBotId, workingStatus } from "./chat-status.js";
import { Composer } from "./Composer.js";
import {
  groupChannelId,
  paneKey,
  type ChatDelivery,
  type ChatMode,
  type ChatTarget,
  type FocusMessage,
} from "./conversation.js";
import { MessageList } from "./MessageList.js";
import { ModelPicker } from "./ModelPicker.js";
import { parseSlashCommand } from "./slash-commands.js";
import { ApprovalPanel, type DecisionRef } from "../approvals/ApprovalPanel.js";
import { BrowserMinimizedDock } from "../browser/BrowserLiveOverlay.js";
import { FilePreviewDialog } from "../files/FilePreview.js";
import { MentionScopeProvider, type OpenBotChat } from "./BotMention.js";
import { useChatActions } from "./useChatActions.js";
import { useChatCommands } from "./useChatCommands.js";
import { useConversation } from "./useConversation.js";
import { useDraft } from "./useDraft.js";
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
   * The chat to show: a direct chat session of the Bot (a Bot has several). It belongs to the
   * Bot that is open when the prop gets its value. Default: the Bot's most recent chat, or a
   * new one with the first message.
   */
  sessionId?: SessionId;
  /**
   * The pane shows another chat than `sessionId`: the Bot's latest chat was loaded, the first
   * message started a chat, or `/new` opened a new one. A skin that lists the chats marks it.
   */
  onSessionChange?: (sessionId: SessionId) => void;
  /** The user started a background Task, from the composer or from a message. */
  onTaskSpawned?: (sessionId: SessionId) => void;
  /** The user asked to see the Task of a "Task Completed" card. */
  onInspectSession?: (sessionId: SessionId) => void;
  /**
   * The user chose "Chat with <Bot>" on a Bot's `@mention` in a message: open the Bot's chat
   * in `projectId`, this chat's Project. Without it a mention is plain text.
   */
  onOpenBotChat?: OpenBotChat;
  /**
   * Text to insert at the composer's caret (for example a file path from the sidebar's quick
   * file navigator). Change `id` for each insertion; `ChatPane` inserts `text` once per `id`
   * and focuses the input.
   */
  pendingInsert?: { id: number; text: string } | null;
  /** The content of the top bar, in place of the name and role of the Bot. */
  header?: ReactNode;
  /** A message to scroll to and mark (a result of the search). A new object scrolls again. */
  focusMessage?: FocusMessage;
  /** "Review" of a large decision (see `ApprovalPanelProps.onReview`). */
  onReviewDecision?: (decision: DecisionRef) => void;
  /**
   * Called when the user clicks a file path in a message that matches a real file in the
   * conversation's Project. When omitted, `ChatPane` opens an in-app preview dialog itself.
   */
  onOpenFile?: (file: SelectedProjectFile, line?: number | null) => void;
}

/**
 * A full-height conversation with a Bot, or with all Bots of a Project in a group chat.
 * Enter sends the draft; ⌘Enter runs it as a background Task. A draft whose first word is a
 * slash command of the host (`/new`) runs that command instead of being sent; `/` opens a
 * popup of the commands. A finished direct chat shows its history with a Resume button in
 * place of the composer. A Bot's `@mention` in a message opens a popover with "Chat with
 * <Bot>" (with `onOpenBotChat`).
 */
export function ChatPane(props: ChatPaneProps): ReactNode {
  const { mode = "dm", botId } = props;
  const projectId = props.projectId ?? undefined;
  const channelId = groupChannelId(props.channelId ?? PROJECT_WORKSPACE_TOPIC, projectId);
  const target: ChatTarget = { mode, botId, projectId, channelId };

  const world = useWorld();
  const chat = useConversation(target, props.sessionId, props.onSessionChange);
  const actions = useChatActions(target, chat, props.onTaskSpawned);
  const { conversation } = chat;

  const group = mode === "group";
  const heading = chatHeading(world, target);
  const bot = activeBot(world, target);
  const working = workingStatus(world, target, conversation);
  const steerable = !group && !!conversation.sessionId && working.botWorking;
  const dmBotId = group ? undefined : targetBotId(world, target);
  const lastMsg = conversation.messages.at(-1);
  const scrollSignal = `${conversation.messages.length}:${lastMsg?.msg_id ?? ""}:${lastMsg?.body.length ?? 0}:${working.busy}:${working.turnTools.length}:${working.activeTools.length}`;
  const scroll = useFollowLatest(chat.viewKey, scrollSignal);

  // The draft belongs to the chat that the skin opened. Images go only into a direct chat.
  const draft = useDraft(props.sessionId ?? paneKey(target));
  const [delivery, setDelivery] = useState<ChatDelivery>("queue");
  const paneRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLDivElement>(null);
  const commands = useChatCommands(mode, dmBotId, projectId, conversation.sessionId);
  const commandRunning = useRef(false);
  const client = useSkinClient();
  const { chats, reload: reloadChats } = useBotChats(group ? undefined : dmBotId);
  const finished =
    !group &&
    !!conversation.sessionId &&
    chats?.find((c) => c.session_id === conversation.sessionId)?.finished_at_ms != null;
  const [resumeError, setResumeError] = useState<string | null>(null);
  const resuming = useRef(false);
  const [previewFile, setPreviewFile] = useState<{
    projectId: ProjectId;
    file: SelectedProjectFile;
    line?: number | null;
  } | null>(null);

  useEffect(() => inputRef.current?.focus(), [chat.viewKey, finished]);
  useEffect(() => setResumeError(null), [chat.viewKey]);
  useEffect(() => setPreviewFile(null), [chat.viewKey]);

  const onOpenFileProp = props.onOpenFile;
  const openResolvedFile = useCallback(
    (resolved: ResolvedProjectFile): void => {
      const selected: SelectedProjectFile = {
        mount_id: resolved.mount_id,
        uri: resolved.uri,
        name: resolved.name,
      };
      if (onOpenFileProp) {
        onOpenFileProp(selected, resolved.line);
        return;
      }
      if (projectId) {
        setPreviewFile({ projectId, file: selected, line: resolved.line });
      }
    },
    [onOpenFileProp, projectId],
  );

  function removeImage(key: string): void {
    draft.removeImage(key);
    inputRef.current?.focus();
  }

  async function deliver(
    body: string,
    how: { steer?: boolean; retryOf?: string; attachments?: OutgoingImage[] } = {},
  ): Promise<void> {
    const sentFrom = chat.key;
    scroll.follow();
    inputRef.current?.focus();
    const queued = !group && working.botWorking;
    const accepted = await actions.send(body, {
      delivery: how.steer ? "steer" : queued ? "queue" : undefined,
      replaces: how.retryOf,
      attachments: how.attachments,
    });
    if (!accepted && !how.retryOf && chat.isOpen(sentFrom)) {
      draft.setText((now) => (now.trim() ? now : body));
    }
  }

  /**
   * Runs slash command `name` with `args`. It never reaches the Bot. On success the draft is
   * cleared and its images are dropped (`/new` opens a new chat with the Bot); on failure the
   * draft stays and the host's error shows.
   */
  function runCommand(name: string, args: string): void {
    if (commandRunning.current) return;
    commandRunning.current = true;
    // `/new` opens another chat of the same Bot: the draft goes if that Bot is still open.
    const ranFrom = chat.paneKey;
    scroll.follow();
    void actions.runCommand(name, args).then((ok) => {
      commandRunning.current = false;
      if (!ok || !chat.isPaneOpen(ranFrom)) return;
      draft.setText("");
      draft.clearImages();
      inputRef.current?.focus();
    });
  }

  /** Sends `body` with the draft's images (`withImages`, the composer) or text only. */
  function submit(body: string, withImages = true): void {
    const command = parseSlashCommand(body, commands);
    if (command) {
      runCommand(command.command.name, command.args);
      return;
    }
    // A group chat takes no images (they stay in the direct chat's draft).
    const attached = withImages && !group ? draft.images : [];
    if ((!body && attached.length === 0) || conversation.sending) return;
    const steer = steerable && delivery === "steer";
    if (attached.length > 0 && steer) {
      draft.setImageError("Images cannot go into the current reply. Choose “Queue message”.");
      return;
    }
    draft.setText("");
    if (attached.length === 0) {
      void deliver(body, { steer });
      return;
    }
    draft.takeImages();
    void Promise.all(attached.map(outgoingImage)).then(
      (outgoing) => {
        attached.forEach((image) => revokeObjectUrl(image.url));
        return deliver(body, { attachments: outgoing });
      },
      (err: unknown) => {
        // Nothing was sent: the draft comes back as it was.
        draft.restoreImages(attached);
        draft.setText((now) => (now.trim() ? now : body));
        draft.setImageError(`An image could not be read: ${errorMessage(err)}`);
      },
    );
  }

  function retry(message: ChatMessage): void {
    if (conversation.sending) return;
    if (draft.text.trim() === message.body) draft.setText("");
    const attachments = (message.attachments ?? [])
      .map(outgoingFromAttachment)
      .filter((image): image is OutgoingImage => image !== null);
    void deliver(message.body, { retryOf: message.msg_id, attachments });
  }

  function spawnTask(brief: string): void {
    void actions.spawnTask(brief, {
      botId: targetBotId(world, target) ?? "bot_main",
      fallbackTitle: "Background task",
    });
  }

  function spawnDraftAsTask(): void {
    const brief = draft.text.trim();
    if (draft.images.length > 0) {
      draft.setImageError("A background Task cannot take images yet. Send them in the chat.");
      return;
    }
    if (!brief) return;
    draft.setText("");
    spawnTask(brief);
  }

  function spinOffTask(message: ChatMessage): void {
    void actions.spawnTask(message.body, { botId: botId ?? null, fallbackTitle: "Follow-up task" });
  }

  function resume(): void {
    const sessionId = conversation.sessionId;
    if (!sessionId || resuming.current) return;
    resuming.current = true;
    setResumeError(null);
    client.chat_resume({ session_id: sessionId }).then(
      () => {
        resuming.current = false;
        reloadChats();
      },
      (err: unknown) => {
        resuming.current = false;
        setResumeError(`Cannot resume the topic: ${errorMessage(err)}`);
      },
    );
  }

  const botCount = world.getBots(projectId).length;
  const headerRole = group
    ? `${botCount} ${botCount === 1 ? "Bot" : "Bots"} listening`
    : (bot?.role ?? "");

  return (
    <div className="bs-root bs-chat-pane" ref={paneRef}>
      <div className="bs-panel bs-chat-shell">
        <header className="bs-chat-topbar">
          {props.header ?? (
            <div className="bs-chat-identity">
              {!group && <StatusDot state={bot?.state ?? "idle"} />}
              <h3 className="bs-chat-heading">{heading}</h3>
              {headerRole && <span className="bs-chat-role">{headerRole}</span>}
            </div>
          )}
        </header>
        <MentionScopeProvider projectId={projectId ?? null} onOpenBotChat={props.onOpenBotChat}>
          <MessageList
            mode={mode}
            projectId={projectId}
            conversation={conversation}
            working={working}
            scroll={scroll}
            focus={props.focusMessage}
            containerRef={paneRef}
            emptyStage={
              <EmptyStage
                face={bot && !group ? <BotFace bot={bot} size={44} /> : <EveryoneFace size={44} />}
                title={group ? "Ask everyone on this Project" : `Ask ${heading} anything`}
                onSend={(text) => submit(text, false)}
                onSpawnTask={spawnTask}
              />
            }
            onRetry={retry}
            onSpinOff={spinOffTask}
            onInspectSession={props.onInspectSession}
            onOpenFile={projectId ? openResolvedFile : undefined}
          />
        </MentionScopeProvider>
        {previewFile && (
          <FilePreviewDialog
            projectId={previewFile.projectId}
            file={previewFile.file}
            line={previewFile.line}
            onOpenFile={(file, line) =>
              setPreviewFile({ projectId: previewFile.projectId, file, line })
            }
            onClose={() => setPreviewFile(null)}
          />
        )}
        {/* The approvals that wait in this chat. */}
        <ApprovalPanel botId={dmBotId} projectId={projectId} onReview={props.onReviewDecision} />
        {finished ? (
          <ResumeBar error={resumeError} onResume={resume} />
        ) : (
          <Composer
            mode={mode}
            projectId={projectId}
            recipient={group ? channelLabel(target) : heading}
            draft={draft.text}
            onDraftChange={draft.setText}
            inputRef={inputRef}
            steerable={steerable}
            delivery={delivery}
            onDeliveryChange={setDelivery}
            sending={conversation.sending}
            onSend={() => submit(draft.text.trim())}
            onSpawnTask={spawnDraftAsTask}
            images={group ? undefined : draft.images}
            onAddImages={group ? undefined : draft.addImages}
            onRemoveImage={removeImage}
            imageError={draft.imageError}
            commands={commands}
            onRunCommand={runCommand}
            error={conversation.error}
            historyError={conversation.historyError}
            pendingInsert={props.pendingInsert}
            modelPicker={<ModelPicker botId={dmBotId} projectId={projectId} containerRef={paneRef} />}
          />
        )}
      </div>
    </div>
  );
}

/** Takes the composer's place in a finished chat: its history stays readable above. */
function ResumeBar({ error, onResume }: { error: string | null; onResume: () => void }): ReactNode {
  return (
    <div className="bs-composer-dock">
      <div className="bs-composer-wrap bs-resume-bar" data-chat-finished="true">
        <BrowserMinimizedDock />
        <div className="bs-resume-row">
          <span className="bs-muted">This topic is finished.</span>
          <button
            type="button"
            className="bs-btn bs-btn-primary bs-with-icon"
            data-action="resume-chat"
            onClick={onResume}
          >
            <Icon name="rotate-ccw" />
            Resume
          </button>
        </div>
        {error && (
          <div className="bs-resume-error" role="alert">
            {error}
          </div>
        )}
      </div>
    </div>
  );
}

function EmptyStage({
  face,
  title,
  onSend,
  onSpawnTask,
}: {
  face: ReactNode;
  title: string;
  onSend: (text: string) => void;
  onSpawnTask: (brief: string) => void;
}): ReactNode {
  return (
    <div className="bs-empty-stage">
      {face}
      <p className="bs-empty-title">{title}</p>
      <p className="bs-empty-sub">
        Enter sends. ⌘Enter starts it as a Task that runs in the background.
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
