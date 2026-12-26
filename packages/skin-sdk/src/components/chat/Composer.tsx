import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ClipboardEvent,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
import type { ChatCommandSpec } from "../../ipc.js";
import { useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldBot } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { BrowserMinimizedDock } from "../browser/BrowserLiveOverlay.js";
import { imageFilesOf, insertAtSelection, type DraftImage } from "./attachments.js";
import "./Composer.css";
import type { ChatDelivery, ChatMode } from "./conversation.js";
import { completedDraft, rankCommands, slashQuery } from "./slash-commands.js";
import { SlashCommandMenu, slashOptionId } from "./SlashCommandMenu.js";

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
  /** Runs the draft as a background Task (⌘Enter). Without it there is no Task button. */
  onSpawnTask?: () => void;
  /** The text of the empty box. Default: from the recipient. */
  placeholder?: string;
  /** A control at the left of the button row, in place of the hints. */
  leading?: ReactNode;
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
  /**
   * The slash commands of this chat. While the draft starts with `/` and the caret is in its
   * first word, a popup lists the ones that match. None: no popup.
   */
  commands?: ChatCommandSpec[];
  /** Runs a command chosen in the popup, with the text after its name. */
  onRunCommand?: (name: string, args: string) => void;
  /** Text inserted externally at the caret (e.g. a file path from Quick Nav). */
  pendingInsert?: { id: number; text: string } | null;
}

const MENTION_AT_END = /(^|\s)@([a-zA-Z0-9_-]*)$/;

const DELIVERY_CHOICES: Array<{ value: ChatDelivery; label: string; title: string }> = [
  { value: "queue", label: "Queue message", title: "Sends the message after the current reply" },
  { value: "steer", label: "Send now", title: "Stops the current reply and sends the message" },
];

/** The name of a Bot after `@`. */
export function botSlug(bot: WorldBot): string {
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

/**
 * The message box at the bottom of the chat pane, with `@bot` autocomplete, the `/` command
 * popup and its buttons.
 */
export function Composer(props: ComposerProps): ReactNode {
  const { mode, recipient, draft, inputRef, steerable, delivery } = props;
  const bots = useWorld().getBots(props.projectId);
  const steering = steerable && delivery === "steer";
  const mentions = mentionSuggestions(bots, draft);
  const images = props.images ?? [];
  // Where the caret goes after the `[image N]` tokens or external path inserts are inserted.
  const pendingCaret = useRef<number | null>(null);
  const lastInsertId = useRef<number | null>(null);
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const onDraftChangeRef = useRef(props.onDraftChange);
  onDraftChangeRef.current = props.onDraftChange;

  useEffect(() => {
    const insert = props.pendingInsert;
    if (!insert || !insert.text || insert.id === lastInsertId.current) return;
    lastInsertId.current = insert.id;
    const input = inputRef.current;
    const current = draftRef.current;
    const start = input?.selectionStart ?? current.length;
    const end = input?.selectionEnd ?? start;
    const next = insertAtSelection(current, start, end, insert.text);
    pendingCaret.current = next.caret;
    setCaret(next.caret);
    setBlurred(false);
    onDraftChangeRef.current(next.text);
    input?.focus();
  }, [props.pendingInsert, inputRef]);

  // The `/` command popup. It follows the caret and the focus; Esc hides it for the text
  // typed so far, and the highlighted row starts at the top for each new text.
  const menuId = useId();
  const [caret, setCaret] = useState(0);
  const [blurred, setBlurred] = useState(false);
  const [dismissedQuery, setDismissedQuery] = useState<string | null>(null);
  const [highlight, setHighlight] = useState<{ query: string; index: number }>({
    query: "",
    index: 0,
  });
  const commands = props.commands ?? [];
  const query = commands.length > 0 ? slashQuery(draft, caret) : null;
  const commandMatches = query === null ? [] : rankCommands(commands, query);
  const menuOpen = commandMatches.length > 0 && !blurred && dismissedQuery !== query;
  const active =
    menuOpen && highlight.query === query
      ? Math.min(highlight.index, commandMatches.length - 1)
      : 0;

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
    setCaret(next.caret);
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

  function onDraftInput(value: string, at: number | null): void {
    const nextCaret = at ?? value.length;
    setCaret(nextCaret);
    setBlurred(false);
    // A new `/` opens the popup again after Esc.
    if (slashQuery(value, nextCaret) === null) setDismissedQuery(null);
    props.onDraftChange(value);
  }

  /** Puts `value` in the draft with the caret at its end. */
  function replaceDraft(value: string): void {
    pendingCaret.current = value.length;
    setCaret(value.length);
    props.onDraftChange(value);
  }

  /** Enter or a click on row `index`: runs the command, or completes it when it needs text. */
  function chooseCommand(index: number): void {
    const match = commandMatches[index];
    if (!match) return;
    const { command } = match;
    const firstWordEnd = draft.search(/\s/);
    const rest = firstWordEnd < 0 ? "" : draft.slice(firstWordEnd).trim();
    if (command.takes_args && !rest) {
      replaceDraft(completedDraft(command, draft));
      inputRef.current?.focus();
      return;
    }
    props.onRunCommand?.(command.name, rest);
  }

  /** Keys of the open `/` popup. Returns `true` when the key was used. */
  function onMenuKey(ev: KeyboardEvent<HTMLTextAreaElement>): boolean {
    const count = commandMatches.length;
    const move = (index: number): void => setHighlight({ query: query ?? "", index });
    const plain = !ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey;
    switch (ev.key) {
      case "ArrowDown":
        move((active + 1) % count);
        return true;
      case "ArrowUp":
        move((active - 1 + count) % count);
        return true;
      case "Tab": {
        if (!plain) return false;
        const match = commandMatches[active];
        if (match) replaceDraft(completedDraft(match.command, draft));
        return true;
      }
      case "Enter":
        // ⌘Enter keeps its meaning (a background Task), Shift+Enter a new line.
        if (!plain) return false;
        chooseCommand(active);
        return true;
      case "Escape":
        setDismissedQuery(query);
        return true;
      default:
        return false;
    }
  }

  function onKeyDown(ev: KeyboardEvent<HTMLTextAreaElement>): void {
    if (ev.nativeEvent.isComposing) return;
    if (menuOpen && onMenuKey(ev)) {
      ev.preventDefault();
      // Esc closes the popup only, not a drawer or dialog around the pane.
      ev.stopPropagation();
      return;
    }
    if (ev.key !== "Enter") return;
    if (ev.metaKey || ev.ctrlKey) {
      ev.preventDefault();
      props.onSpawnTask?.();
    } else if (!ev.shiftKey) {
      ev.preventDefault();
      props.onSend();
    }
  }

  let placeholder = props.placeholder ?? `Write to ${recipient}…`;
  if (mode === "group" && !props.placeholder) placeholder = `Write to ${recipient} (@ asks one Bot)…`;
  else if (steering) placeholder = `Message ${recipient} now: this stops the current reply…`;
  else if (steerable) placeholder = `Queue a message for ${recipient}…`;

  const sendLabel = steering ? "Send now" : steerable ? "Queue message" : "Send message";

  let hints: ReactNode = <span className="bs-muted bs-composer-hint">↵ send · ⌘↵ background task</span>;
  if (props.leading !== undefined) hints = props.leading;
  else if (mode === "group") {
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
        {menuOpen && (
          <SlashCommandMenu
            id={menuId}
            matches={commandMatches}
            active={active}
            onHover={(index) => setHighlight({ query: query ?? "", index })}
            onChoose={chooseCommand}
          />
        )}
        {mentions.length > 0 && (
          <div className="bs-autocomplete" data-testid="mention-autocomplete">
            {mentions.map((bot) => (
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
        <BrowserMinimizedDock />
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
            aria-autocomplete={commands.length > 0 ? "list" : undefined}
            aria-controls={menuOpen ? menuId : undefined}
            aria-activedescendant={menuOpen ? slashOptionId(menuId, active) : undefined}
            onChange={(ev) => onDraftInput(ev.target.value, ev.target.selectionStart)}
            onSelect={(ev) => {
              // React reports a key's selection after its keydown handler ran; a caret that
              // the composer is about to move (a completion) wins over that old one.
              if (pendingCaret.current === null) setCaret(ev.currentTarget.selectionStart ?? 0);
            }}
            onFocus={() => setBlurred(false)}
            onBlur={() => setBlurred(true)}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
          />
          <div className="bs-composer-bar">
            <div className="bs-composer-hints">{hints}</div>
            <div className="bs-composer-actions">
              {props.modelPicker}
              {props.onSpawnTask && (
                <button
                  type="button"
                  className="bs-task-shortcut-btn bs-with-icon"
                  data-action="spawn-draft-task"
                  title="Run it as a Task in the background (⌘Enter)"
                  onClick={props.onSpawnTask}
                >
                  <Icon name="zap" />
                  Task
                </button>
              )}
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
