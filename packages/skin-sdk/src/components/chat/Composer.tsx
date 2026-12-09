import {
  useLayoutEffect,
  useRef,
  type ClipboardEvent,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
import { useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldBot } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { imageFilesOf, insertAtSelection, type DraftImage } from "./attachments.js";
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
  /**
   * Images in the draft (direct chat only). Without `onAddImages` the composer takes no
   * images: a paste of an image does nothing, as before.
   */
  images?: DraftImage[];
  /** Adds pasted files to the draft; returns the labels of the images it took. */
  onAddImages?: (files: File[]) => string[];
  onRemoveImage?: (key: string) => void;
  /** Why an image was not attached or cannot be sent. */
  imageError?: string | null;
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
  const images = props.images ?? [];
  // Where the caret goes after the `[image N]` tokens are inserted.
  const pendingCaret = useRef<number | null>(null);

  useLayoutEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.style.height = "auto";
    input.style.height = `${Math.min(150, Math.max(22, input.scrollHeight))}px`;
    if (pendingCaret.current !== null) {
      input.setSelectionRange(pendingCaret.current, pendingCaret.current);
      pendingCaret.current = null;
    }
  }, [draft, inputRef]);

  /** Attaches `files` and puts their `[image N]` tokens in place of the selection. */
  function attach(files: File[]): void {
    const labels = props.onAddImages?.(files) ?? [];
    if (labels.length === 0) return;
    const input = inputRef.current;
    const start = input?.selectionStart ?? draft.length;
    const end = input?.selectionEnd ?? start;
    const tokens = labels.map((label) => `[${label}]`).join(" ");
    const next = insertAtSelection(draft, start, end, tokens);
    pendingCaret.current = next.caret;
    props.onDraftChange(next.text);
    input?.focus();
  }

  function onPaste(ev: ClipboardEvent<HTMLTextAreaElement>): void {
    if (!props.onAddImages) return;
    // Text wins: an app that copies text often adds a picture of it (a text paste is unchanged).
    if (ev.clipboardData.getData("text/plain")) return;
    const files = imageFilesOf(ev.clipboardData);
    if (files.length === 0) return;
    ev.preventDefault();
    attach(files);
  }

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
        {/*
          No drag and drop of files: in the desktop app, Tauri's own file-drop handler takes
          the drop before the page sees it, and turning it off would let the web view open a
          dropped file in the skin window.
        */}
        <div className="bs-composer-box">
          {images.length > 0 && (
            <div className="bs-composer-attachments" data-testid="composer-attachments">
              {images.map((image) => (
                <div
                  key={image.key}
                  className="bs-composer-thumb"
                  data-attachment-label={image.label}
                  title={image.file.name || `[${image.label}]`}
                >
                  {image.url ? (
                    <img src={image.url} alt={`[${image.label}]`} />
                  ) : (
                    <span className="bs-composer-thumb-fallback" aria-hidden="true" />
                  )}
                  <span className="bs-composer-thumb-label">[{image.label}]</span>
                  <button
                    type="button"
                    className="bs-composer-thumb-remove"
                    data-action="remove-attachment"
                    aria-label={`Remove [${image.label}]`}
                    title={`Remove [${image.label}]`}
                    onClick={() => props.onRemoveImage?.(image.key)}
                  >
                    ✕
                  </button>
                </div>
              ))}
            </div>
          )}
          <textarea
            ref={inputRef}
            className="bs-composer-input"
            rows={1}
            placeholder={placeholder}
            data-field="chat-input"
            value={draft}
            onChange={(ev) => props.onDraftChange(ev.target.value)}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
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
                disabled={props.sending || (!draft.trim() && images.length === 0)}
                onClick={props.onSend}
              >
                <Icon name="arrow-up" />
              </button>
            </div>
          </div>
        </div>
        {props.imageError && (
          <div className="bs-error" data-testid="attachment-error" role="alert">
            {props.imageError}
          </div>
        )}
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
