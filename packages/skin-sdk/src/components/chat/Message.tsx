import { memo, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import type { ChatMessage, SessionId } from "../../types.js";
import { Markdown } from "../../ui/Markdown.js";
import type { ChatDelivery, ChatMode } from "./conversation.js";
import { TaskCallbackCard } from "./TaskCallbackCard.js";

export interface MessageProps {
  message: ChatMessage;
  mode: ChatMode;
  /** The note under a message that was sent while the Bot was working. */
  delivery?: ChatDelivery;
  /** Retry of a failed message is off while another message is on its way. */
  retryDisabled: boolean;
  onRetry: (message: ChatMessage) => void;
  /** The user asked for the menu of the message, at viewport point (`x`, `y`). */
  onOpenMenu: (message: ChatMessage, x: number, y: number) => void;
  onInspectSession?: (sessionId: SessionId) => void;
}

/**
 * The text of a message. It renders again only when the text changes, so a long transcript
 * costs little while a reply streams in.
 */
const MessageBody = memo(function MessageBody({ text }: { text: string }): ReactNode {
  return (
    <div className="bs-msg-body">
      <Markdown text={text} />
    </div>
  );
});

/** One message of the transcript. Its right-click menu has "Spin off as Task" and "Copy text". */
export function Message(props: MessageProps): ReactNode {
  const { message, delivery } = props;
  const menuable = !message.failed && !message.task_callback && !!message.body.trim();
  // In a direct chat every reply is from the same Bot: no name above each message.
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
      tabIndex={menuable ? 0 : undefined}
      aria-haspopup={menuable ? "menu" : undefined}
      onContextMenu={menuable ? onContextMenu : undefined}
      onKeyDown={menuable ? onKeyDown : undefined}
    >
      {showAuthor && (
        <div className="bs-msg-head">
          <span className="bs-msg-author">{message.sender_name ?? message.sender_id}</span>
        </div>
      )}
      <MessageBody text={message.body} />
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
              ? "Steered the current reply"
              : "Queued · sent after the current reply"}
          </div>
        )
      )}
    </div>
  );
}
