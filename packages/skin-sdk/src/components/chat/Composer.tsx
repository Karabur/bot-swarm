import { useLayoutEffect, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldBot } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import "./Composer.css";
import type { ChatDelivery, ChatMode } from "./conversation.js";
import { DeliveryToggle } from "./DeliveryToggle.js";
import { MentionMenu } from "./MentionMenu.js";
import { botSlug, insertMention, mentionPrefix, mentionSuggestions } from "./mentions.js";

export interface ComposerProps {
  mode: ChatMode;
  /** The Project whose Bots the user can mention. */
  projectId?: ProjectId;
  /** Who reads the message, for the placeholder: the Bot's name, or the channel's short name. */
  recipient: string;
  draft: string;
  onDraftChange: (draft: string) => void;
  /** The textarea. The chat pane puts the focus in it. */
  inputRef: RefObject<HTMLTextAreaElement | null>;
  /** The Bot is working on a reply that can be steered: the composer offers Queue / Steer. */
  steerable: boolean;
  /** Queue (after the current reply) or Steer (interrupt and redirect) while the Bot works. */
  delivery: ChatDelivery;
  onDeliveryChange: (delivery: ChatDelivery) => void;
  /** A message is on its way to the host: Send is off. */
  sending: boolean;
  /** Enter, or the Send button. */
  onSend: () => void;
  /** ⌘Enter, or the Task button: the draft runs as a background Task. */
  onSpawnTask: () => void;
  /** Why the last send or Task failed. */
  error: string | null;
  historyError?: string;
  /** The model indicator, in a direct chat. */
  modelPicker?: ReactNode;
}

/** The message box at the bottom of the chat pane, with `@bot` autocomplete and its buttons. */
export function Composer(props: ComposerProps): ReactNode {
  const { mode, recipient, draft, inputRef, steerable, delivery } = props;
  const bots = useWorld().getBots(props.projectId);
  const steering = steerable && delivery === "steer";

  // The textarea is as tall as its text, from one line up to 150 px.
  useLayoutEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.style.height = "auto";
    input.style.height = `${Math.min(150, Math.max(22, input.scrollHeight))}px`;
  }, [draft, inputRef]);

  function mention(bot: WorldBot): void {
    props.onDraftChange(insertMention(draft, bot));
    inputRef.current?.focus();
  }

  function onKeyDown(ev: KeyboardEvent<HTMLTextAreaElement>): void {
    if (ev.key !== "Enter") return;
    if (ev.metaKey || ev.ctrlKey) {
      ev.preventDefault();
      props.onSpawnTask();
    } else if (!ev.shiftKey) {
      // Shift+Enter starts a new line.
      ev.preventDefault();
      props.onSend();
    }
  }

  let placeholder = `Message ${recipient}…`;
  if (mode === "group") placeholder = `Message #${recipient} (@ to mention a Bot)…`;
  else if (steering) placeholder = `Steer ${recipient}: interrupts and redirects the current reply…`;
  else if (steerable) placeholder = `Queue a message: ${recipient} reads it after the current reply…`;

  const sendLabel = steering ? "Steer the current reply" : steerable ? "Queue message" : "Send message";

  let hints: ReactNode = <span className="bs-muted bs-composer-hint">↵ send · ⌘↵ background task</span>;
  if (mode === "group") {
    hints = bots.slice(0, 4).map((bot) => (
      <button
        key={bot.id}
        type="button"
        className="bs-mention-pill"
        title={`Mention ${bot.name}`}
        onClick={() => mention(bot)}
      >
        @{botSlug(bot)}
      </button>
    ));
  } else if (steerable) {
    hints = (
      <DeliveryToggle
        delivery={delivery}
        onChange={(next) => {
          props.onDeliveryChange(next);
          inputRef.current?.focus();
        }}
      />
    );
  }

  return (
    <div className="bs-composer-dock">
      <div className="bs-composer-wrap">
        <MentionMenu bots={mentionSuggestions(bots, mentionPrefix(draft))} onPick={mention} />
        <div className="bs-composer-box">
          <textarea
            ref={inputRef}
            className="bs-composer-input"
            rows={1}
            placeholder={placeholder}
            data-field="chat-input"
            value={draft}
            onChange={(ev) => props.onDraftChange(ev.target.value)}
            onKeyDown={onKeyDown}
          />
          <div className="bs-composer-bar">
            <div className="bs-composer-hints">{hints}</div>
            <div className="bs-composer-actions">
              {props.modelPicker}
              <button
                type="button"
                className="bs-task-shortcut-btn bs-with-icon"
                data-action="spawn-draft-task"
                title="Run prompt as an isolated background Task (⌘Enter)"
                onClick={props.onSpawnTask}
              >
                <Icon name="zap" />
                Task
              </button>
              <button
                type="button"
                className="bs-send-btn"
                data-action="send-chat"
                title={`${sendLabel} (Enter)`}
                aria-label={sendLabel}
                disabled={props.sending || !draft.trim()}
                onClick={props.onSend}
              >
                <Icon name="arrow-up" />
              </button>
            </div>
          </div>
        </div>
        {props.error && <div className="bs-error">{props.error}</div>}
        {props.historyError && (
          <div className="bs-muted" data-testid="history-error">
            Earlier messages could not be loaded: {props.historyError}
          </div>
        )}
      </div>
    </div>
  );
}
