import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from "react";
import type {
  ChatAttachment,
  ChatMessage,
  ProjectId,
  ResolvedProjectFile,
  SessionId,
  TaskCallbackEvent,
} from "../../types.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import { BotFace } from "../../ui/BotFace.js";
import { Icon } from "../../ui/Icon.js";
import { ImageOverlay } from "../../ui/ImageOverlay.js";
import { Markdown, type RenderImageRef } from "../../ui/Markdown.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { renderBotMention } from "./BotMention.js";
import { isSessionDivider, type ChatDelivery, type ChatMode } from "./conversation.js";
import {
  describeAttachment,
  loadAttachmentImage,
  MessageAttachments,
} from "./MessageAttachments.js";
import { FinishedToolCalls } from "./ToolCalls.js";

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
  onOpenFile?: (file: ResolvedProjectFile) => void;
}

const MessageBody = memo(function MessageBody({
  text,
  projectId,
  sessionId,
  streaming,
  renderImageRef,
  onOpenFile,
}: {
  text: string;
  projectId?: ProjectId;
  sessionId?: SessionId;
  streaming?: boolean;
  renderImageRef?: RenderImageRef;
  onOpenFile?: (file: ResolvedProjectFile) => void;
}): ReactNode {
  return (
    <div className="bs-msg-body">
      <Markdown
        text={text}
        renderMention={renderBotMention}
        renderImageRef={renderImageRef}
        projectId={projectId}
        sessionId={sessionId}
        onOpenFile={onOpenFile}
        deferFileResolve={streaming}
      />
    </div>
  );
});

function formatMessageTimestamp(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "";
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "";
  const sameYear = date.getFullYear() === new Date().getFullYear();
  return date.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    ...(sameYear ? {} : { year: "numeric" }),
    hour: "numeric",
    minute: "2-digit",
  });
}

/**
 * One message of the transcript. Its right-click menu has "Spin off as Task" and "Copy text".
 * A Bot's `@mention` in it opens a popover with "Chat with <Bot>" (see `BotMention`).
 */
export function Message(props: MessageProps): ReactNode {
  const { message, delivery } = props;
  const world = useWorld();
  const client = useSkinClient();
  const [preview, setPreview] = useState<{ src: string; attachment: ChatAttachment } | null>(null);
  const previewReqRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const showAttachments =
    !!message.attachments &&
    message.attachments.length > 0 &&
    message.attachments.some((a) => Boolean(a.preview_url) || (Boolean(a.id) && Boolean(props.sessionId)));

  const attachmentsByLabel = useMemo(() => {
    if (!showAttachments || !message.attachments) return null;
    const map = new Map<string, ChatAttachment>();
    for (const attachment of message.attachments) {
      if (!map.has(attachment.label)) map.set(attachment.label, attachment);
    }
    return map;
  }, [showAttachments, message.attachments]);

  const openAttachment = useCallback(
    (attachment: ChatAttachment): void => {
      const req = ++previewReqRef.current;
      if (attachment.preview_url) {
        setPreview({ src: attachment.preview_url, attachment });
        return;
      }
      if (!attachment.id || !props.sessionId) return;
      void loadAttachmentImage(client, props.sessionId, attachment.id).then(
        (src) => {
          if (mountedRef.current && previewReqRef.current === req) {
            setPreview({ src, attachment });
          }
        },
        () => {},
      );
    },
    [client, props.sessionId],
  );

  const renderImageRef = useMemo<RenderImageRef | undefined>(() => {
    if (!attachmentsByLabel) return undefined;
    return (label: string, key: string): ReactNode => {
      const attachment = attachmentsByLabel.get(label);
      if (!attachment) return `[${label}]`;
      return (
        <button
          key={key}
          type="button"
          className="bs-image-ref"
          data-image-ref={label}
          title={describeAttachment(attachment)}
          onClick={() => openAttachment(attachment)}
        >
          {label}
        </button>
      );
    };
  }, [attachmentsByLabel, openAttachment]);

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
  const externalSource =
    message.source && message.source !== "local" ? message.source : undefined;
  const sourceLabel =
    message.source_label ?? (externalSource === "telegram" ? "Telegram" : externalSource);
  const showAuthor =
    Boolean(externalSource) || !(props.mode === "dm" && message.sender_kind === "bot");
  const timestamp = formatMessageTimestamp(message.created_at_ms);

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
      data-source={externalSource}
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
          {sourceLabel && (
            <span
              className="bs-msg-source-tag"
              data-source-tag={externalSource}
              title={`Message from ${sourceLabel}`}
            >
              {externalSource === "telegram" && <Icon name="send" className="bs-msg-source-icon" />}
              <span>{sourceLabel}</span>
            </span>
          )}
        </div>
      )}
      {(message.body || !showAttachments) && (
        <MessageBody
          text={message.body}
          projectId={props.projectId}
          sessionId={props.sessionId}
          streaming={Boolean(message.streaming)}
          renderImageRef={renderImageRef}
          onOpenFile={props.onOpenFile}
        />
      )}
      {!message.streaming && message.tool_calls && message.tool_calls.length > 0 && (
        <FinishedToolCalls tools={message.tool_calls} />
      )}
      {showAttachments && message.attachments && (
        <MessageAttachments
          attachments={message.attachments}
          sessionId={props.sessionId}
          onOpen={(src, attachment) => {
            previewReqRef.current += 1;
            setPreview({ src, attachment });
          }}
        />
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
      {timestamp && (
        <time
          className="bs-msg-time"
          data-testid="message-time"
          dateTime={new Date(message.created_at_ms).toISOString()}
        >
          {timestamp}
        </time>
      )}
      {preview && (
        <ImageOverlay
          src={preview.src}
          alt={preview.attachment.label}
          caption={describeAttachment(preview.attachment)}
          onClose={() => {
            previewReqRef.current += 1;
            setPreview(null);
          }}
        />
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
