import { useLayoutEffect, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldBot } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import "./Composer.css";
import type { ChatDelivery, ChatMode } from "./conversation.js";

export interface ComposerProps {
  mode: ChatMode;
  projectId?: ProjectId;
  recipient: string;
  draft: string;
  onDraftChange: (draft: string) => void;
  inputRef: RefObject<HTMLTextAreaElement | null>;
  steerable: boolean;
  delivery: ChatDelivery;
  onDeliveryChange: (delivery: ChatDelivery) => void;
  sending: boolean;
  onSend: () => void;
  onSpawnTask: () => void;
  error: string | null;
  historyError?: string;
  modelPicker?: ReactNode;
}

const MENTION_AT_END = /(^|\s)@([a-zA-Z0-9_-]*)$/;

const DELIVERY_CHOICES: Array<{ value: ChatDelivery; label: string; title: string }> = [
  { value: "queue", label: "Queue", title: "Send after the current reply ends" },
  { value: "steer", label: "Steer", title: "Interrupt the current reply and redirect it now" },
];

function botSlug(bot: WorldBot): string {
  return bot.id.replace(/^bot_/, "");
}

function mentionSuggestions(bots: WorldBot[], draft: string): WorldBot[] {
  const prefix = MENTION_AT_END.exec(draft)?.[2] ?? null;
  if (prefix === null) return [];
  const needle = prefix.toLowerCase();
  return bots.filter(
    (bot) =>
      botSlug(bot).toLowerCase().startsWith(needle) || bot.name.toLowerCase().startsWith(needle),
  );
}

function insertMention(draft: string, bot: WorldBot): string {
  const mention = `@${botSlug(bot)} `;
  if (MENTION_AT_END.test(draft)) {
    return draft.replace(MENTION_AT_END, (_match, before: string) => `${before}${mention}`);
  }
  const separator = draft.length > 0 && !draft.endsWith(" ") ? " " : "";
  return `${draft}${separator}${mention}`;
}

/** The message box at the bottom of the chat pane, with `@bot` autocomplete and its buttons. */
export function Composer(props: ComposerProps): ReactNode {
  const { mode, recipient, draft, inputRef, steerable, delivery } = props;
  const bots = useWorld().getBots(props.projectId);
  const steering = steerable && delivery === "steer";
  const matches = mentionSuggestions(bots, draft);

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
      <div
        className="bs-delivery-toggle"
        role="group"
        aria-label="While the Bot is working"
        data-testid="delivery-toggle"
      >
        {DELIVERY_CHOICES.map((choice) => (
          <button
            key={choice.value}
            type="button"
            data-delivery={choice.value}
            aria-pressed={delivery === choice.value}
            title={choice.title}
            onClick={() => {
              props.onDeliveryChange(choice.value);
              inputRef.current?.focus();
            }}
          >
            {choice.label}
          </button>
        ))}
      </div>
    );
  }

  return (
    <div className="bs-composer-dock">
      <div className="bs-composer-wrap">
        {matches.length > 0 && (
          <div className="bs-autocomplete" data-testid="mention-autocomplete">
            {matches.map((bot) => (
              <button
                key={bot.id}
                type="button"
                className="bs-btn"
                data-mention-bot={bot.id}
                onClick={() => mention(bot)}
              >
                @{botSlug(bot)} ({bot.name})
              </button>
            ))}
          </div>
        )}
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
