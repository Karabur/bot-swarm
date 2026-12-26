import { memo, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import type { ChatMessage, ProjectId, SessionId, TaskCallbackEvent } from "../../types.js";
import { useWorld } from "../../sdk-context.js";
import { BotFace } from "../../ui/BotFace.js";
import { Icon } from "../../ui/Icon.js";
import { Markdown } from "../../ui/Markdown.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { renderBotMention } from "./BotMention.js";
import { isSessionDivider, type ChatDelivery, type ChatMode } from "./conversation.js";
import { MessageAttachments } from "./MessageAttachments.js";

export interface MessageProps {
  message: ChatMessage;
  mode: ChatMode;
  delivery?: ChatDelivery;
  /** The search brought the user to this message: it is marked for a moment. */
  found?: boolean;
  /** The Project of the conversation (used to resolve relative local Markdown images). */
  projectId?: ProjectId;
  /** The direct chat session of the message (its stored images are read from it). */
  sessionId?: SessionId;
  retryDisabled: boolean;
  onRetry: (message: ChatMessage) => void;
  onOpenMenu: (message: ChatMessage, x: number, y: number) => void;
  onInspectSession?: (sessionId: SessionId) => void;
}

const MessageBody = memo(function MessageBody({
  text,
  projectId,
  sessionId,
}: {
  text: string;
  projectId?: ProjectId;
  sessionId?: SessionId;
}): ReactNode {
  return (
    <div className="bs-msg-body">
      <Markdown
        text={text}
        renderMention={renderBotMention}
        projectId={projectId}
        sessionId={sessionId}
      />
    </div>
  );
});

/**
 * One message of the transcript. Its right-click menu has "Spin off as Task" and "Copy text".
 * A Bot's `@mention` in it opens a popover with "Chat with <Bot>" (see `BotMention`).
 */
export function Message(props: MessageProps): ReactNode {
  const { message, delivery } = props;
  const world = useWorld();
  const bot =
    message.sender_kind === "bot" ? world.getBots().find((b) => b.id === message.sender_id) : undefined;
  if (isSessionDivider(message)) {
    return (
      <div
        className="bs-msg-divider"
        role="separator"
        data-msg-id={message.msg_id}
        data-sender-kind={message.sender_kind}
        data-testid="session-divider"
      >
        <span>{message.body}</span>
      </div>
    );
  }
  const menuable = !message.failed && !message.task_callback && !!message.body.trim();
  const showAuthor = !(props.mode === "dm" && message.sender_kind === "bot");

  function onContextMenu(ev: MouseEvent): void {
    ev.preventDefault();
    props.onOpenMenu(message, ev.clientX, ev.clientY);
  }

  function onKeyDown(ev: KeyboardEvent<HTMLDivElement>): void {
    if (ev.key === "ContextMenu" || (ev.key === "F10" && ev.shiftKey)) {
      ev.preventDefault();
      const box = ev.currentTarget.getBoundingClientRect();
      props.onOpenMenu(message, box.left + 12, box.bottom);
    }
  }

  return (
    <div
      className="bs-msg"
      data-msg-id={message.msg_id}
      data-sender-kind={message.sender_kind}
      data-failed={message.failed ? "true" : undefined}
      data-found={props.found || undefined}
      tabIndex={menuable ? 0 : undefined}
      aria-haspopup={menuable ? "menu" : undefined}
      onContextMenu={menuable ? onContextMenu : undefined}
      onKeyDown={menuable ? onKeyDown : undefined}
    >
      {showAuthor && (
        <div className="bs-msg-head">
          {bot && <BotFace bot={bot} size={18} />}
          <span className="bs-msg-author">{message.sender_name ?? message.sender_id}</span>
        </div>
      )}
      {(message.body || !message.attachments?.length) && (
        <MessageBody text={message.body} projectId={props.projectId} sessionId={props.sessionId} />
      )}
      {message.attachments && message.attachments.length > 0 && (
        <MessageAttachments attachments={message.attachments} sessionId={props.sessionId} />
      )}
      {message.failed ? (
        <div className="bs-msg-failed">
          <span>Not sent</span>
          <button
            type="button"
            className="bs-ghost-action"
            data-action="retry-send"
            data-msg-id={message.msg_id}
            disabled={props.retryDisabled}
            onClick={() => props.onRetry(message)}
          >
            Retry
          </button>
        </div>
      ) : message.task_callback ? (
        <TaskCallbackCard
          callback={message.task_callback}
          onInspectSession={props.onInspectSession}
        />
      ) : (
        delivery && (
          <div className="bs-msg-delivery" data-delivery={delivery}>
            {delivery === "steer"
              ? "Sent at once"
              : "Queued after the current reply"}
          </div>
        )
      )}
    </div>
  );
}

function TaskCallbackCard({
  callback,
  onInspectSession,
}: {
  callback: TaskCallbackEvent;
  onInspectSession?: (sessionId: SessionId) => void;
}): ReactNode {
  return (
    <div className="bs-callback-card" data-task-callback={callback.task_session_id}>
      <div className="bs-row">
        <StatusDot state={callback.status} />
        <strong>{callback.title}</strong>
        <span className="bs-badge">{callback.status}</span>
      </div>
      {callback.worktree_branch && (
        <span className="bs-muted">Branch: {callback.worktree_branch}</span>
      )}
      <div className="bs-row">
        <button
          type="button"
          className="bs-ghost-action bs-with-icon"
          data-action="inspect-callback"
          onClick={() => onInspectSession?.(callback.task_session_id)}
        >
          Inspect Task
          <Icon name="arrow-right" />
        </button>
      </div>
    </div>
  );
}
