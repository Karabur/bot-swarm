import { useState, type ReactNode } from "react";
import type { ChatMessage, SessionId } from "../../types.js";
import type { WorkingStatus } from "./chat-status.js";
import type { ChatMode, Conversation } from "./conversation.js";
import { Message } from "./Message.js";
import "./MessageList.css";
import { MessageMenu } from "./MessageMenu.js";
import type { FollowLatest } from "./useFollowLatest.js";

export interface MessageListProps {
  mode: ChatMode;
  conversation: Conversation;
  /** Whether a Bot is working now. While one is, a "working" row ends the list. */
  working: WorkingStatus;
  /** Keeps the latest message in view (see `useFollowLatest`). */
  scroll: FollowLatest;
  /** The chat pane. The menu of a message goes into it. */
  container: HTMLElement | null;
  /** Shown while the conversation has no messages. */
  emptyStage: ReactNode;
  /** The user asked to send a failed message again. */
  onRetry: (message: ChatMessage) => void;
  /** The user chose "Spin off as Task" in the menu of a message. */
  onSpinOff: (message: ChatMessage) => void;
  onInspectSession?: (sessionId: SessionId) => void;
}

/** The transcript of a conversation: its messages, oldest first, in a list that scrolls. */
export function MessageList(props: MessageListProps): ReactNode {
  const { conversation, working, scroll, container } = props;
  const { messages, deliveredAs } = conversation;
  /** The message whose right-click menu is open, and where the menu opened. */
  const [menu, setMenu] = useState<{ message: ChatMessage; x: number; y: number } | null>(null);

  return (
    <>
      <div className="bs-chat-scroll" ref={scroll.ref} onScroll={scroll.onScroll}>
        <div className="bs-chat-column">
          {messages.length === 0 && props.emptyStage}
          {messages.map((message) => {
            // A reply that has no text yet shows as the "working" row below instead.
            if (message.streaming && !message.body.trim()) return null;
            const how = deliveredAs[message.msg_id];
            return (
              <Message
                key={message.msg_id}
                message={message}
                mode={props.mode}
                // "Queued" only while the reply before it is still running.
                delivery={how === "queue" && !working.busy ? undefined : how}
                retryDisabled={conversation.sending}
                onRetry={props.onRetry}
                onOpenMenu={(opened, x, y) => setMenu({ message: opened, x, y })}
                onInspectSession={props.onInspectSession}
              />
            );
          })}
          {working.busy && (
            <div className="bs-working" role="status" aria-live="polite" data-testid="bot-working">
              <span className="bs-working-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </span>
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
