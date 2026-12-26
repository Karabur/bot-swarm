import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import type { ChatMessage, ProjectId, SessionId } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import type { WorkingStatus } from "./chat-status.js";
import type { ChatMode, Conversation, FocusMessage } from "./conversation.js";
import { Message } from "./Message.js";
import "./MessageList.css";
import { MessageMenu } from "./MessageMenu.js";
import type { FollowLatest } from "./useFollowLatest.js";

export interface MessageListProps {
  mode: ChatMode;
  projectId?: ProjectId;
  conversation: Conversation;
  working: WorkingStatus;
  scroll: FollowLatest;
  /** The message to scroll to and mark. */
  focus?: FocusMessage;
  containerRef: RefObject<HTMLDivElement | null>;
  emptyStage: ReactNode;
  onRetry: (message: ChatMessage) => void;
  onSpinOff: (message: ChatMessage) => void;
  onInspectSession?: (sessionId: SessionId) => void;
}

/** The transcript of a conversation: its messages, oldest first, in a list that scrolls. */
export function MessageList(props: MessageListProps): ReactNode {
  const { conversation, working, scroll, containerRef, focus } = props;
  const { messages, deliveredAs } = conversation;
  const [menu, setMenu] = useState<{ message: ChatMessage; x: number; y: number } | null>(null);
  const container = containerRef.current;

  // One time for each request, when the history is there. After that the user scrolls freely.
  const shownFocus = useRef<FocusMessage | undefined>(undefined);
  useEffect(() => {
    if (!focus || shownFocus.current === focus) return;
    if (scroll.showMessage(focus.msgId)) shownFocus.current = focus;
  });
  const olderFocus =
    focus !== undefined && messages.length > 0 && !messages.some((m) => m.msg_id === focus.msgId);

  return (
    <>
      <div className="bs-chat-scroll" ref={scroll.ref} onScroll={scroll.onScroll}>
        <div className="bs-chat-column">
          {messages.length === 0 && props.emptyStage}
          {olderFocus && (
            <div className="bs-msg-divider" role="note">
              <span>The message you looked for is older than the messages shown here.</span>
            </div>
          )}
          {messages.map((message) => {
            if (message.streaming && !message.body.trim()) return null;
            const how = deliveredAs[message.msg_id];
            return (
              <Message
                key={message.msg_id}
                message={message}
                mode={props.mode}
                projectId={props.projectId}
                found={message.msg_id === focus?.msgId}
                delivery={how === "queue" && !working.botWorking ? undefined : how}
                sessionId={conversation.sessionId}
                retryDisabled={conversation.sending}
                onRetry={props.onRetry}
                onOpenMenu={(opened, x, y) => setMenu({ message: opened, x, y })}
                onInspectSession={props.onInspectSession}
              />
            );
          })}
          {working.busy && (
            <div className="bs-working" role="status" aria-live="polite" data-testid="bot-working">
              <Icon name="brain" className="bs-working-icon" />
              <span>{working.label}</span>
            </div>
          )}
        </div>
      </div>
      {menu && container && (
        <MessageMenu
          key={`${menu.message.msg_id}:${menu.x}:${menu.y}`}
          {...menu}
          container={container}
          onSpinOff={props.onSpinOff}
          onClose={() => setMenu(null)}
        />
      )}
    </>
  );
}
