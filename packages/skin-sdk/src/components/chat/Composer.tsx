import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  type RefObject,
} from "react";
import type { ChatCommandSpec } from "../../ipc.js";
import { useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldBot } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { ImageOverlay } from "../../ui/ImageOverlay.js";
import { BrowserMinimizedDock } from "../browser/BrowserLiveOverlay.js";
import {
  describeDraftImage,
  imageFilesOf,
  insertAtSelection,
  readAsDataUrl,
  tokenizeImageRefs,
  type DraftImage,
} from "./attachments.js";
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
  inputRef: RefObject<HTMLDivElement | null>;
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
const ZWSP = "\u200B";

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

function stripZwsp(value: string): string {
  return value.includes(ZWSP) ? value.replaceAll(ZWSP, "") : value;
}

function countCleanChars(data: string, upTo: number): number {
  let count = 0;
  const limit = Math.min(upTo, data.length);
  for (let i = 0; i < limit; i += 1) {
    if (data[i] !== ZWSP) count += 1;
  }
  return count;
}

function rawIndexForCleanOffset(data: string, cleanOffset: number): number {
  if (cleanOffset <= 0) {
    let i = 0;
    while (i < data.length && data[i] === ZWSP) i += 1;
    return i;
  }
  let seen = 0;
  for (let i = 0; i < data.length; i += 1) {
    if (data[i] !== ZWSP) {
      seen += 1;
      if (seen === cleanOffset) return i + 1;
    }
  }
  return data.length;
}

function isBlockTag(tagName: string): boolean {
  return tagName === "DIV" || tagName === "P" || tagName === "LI";
}

interface EditorState {
  text: string;
  start: number;
  end: number;
  hasSelection: boolean;
  chipSig: string;
}

/**
 * Serializes the contenteditable composer DOM back to the canonical draft string (with `[image N]`
 * tokens) and maps the active DOM selection into character offsets of that string.
 */
function readEditorState(root: HTMLElement): EditorState {
  const sel = typeof window !== "undefined" ? window.getSelection() : null;
  const anchorNode = sel && sel.rangeCount > 0 && sel.anchorNode && root.contains(sel.anchorNode)
    ? sel.anchorNode
    : null;
  const focusNode = sel && sel.rangeCount > 0 && sel.focusNode && root.contains(sel.focusNode)
    ? sel.focusNode
    : null;
  const anchorRaw = sel?.anchorOffset ?? 0;
  const focusRaw = sel?.focusOffset ?? 0;

  let text = "";
  const chips: string[] = [];
  let anchorOffset: number | null = null;
  let focusOffset: number | null = null;

  function walk(node: Node): void {
    if (node.nodeType === Node.TEXT_NODE) {
      const data = node.textContent ?? "";
      if (node === anchorNode) anchorOffset = text.length + countCleanChars(data, anchorRaw);
      if (node === focusNode) focusOffset = text.length + countCleanChars(data, focusRaw);
      text += stripZwsp(data);
      return;
    }
    if (!(node instanceof HTMLElement)) return;

    const imageRef = node.dataset.imageRef;
    if (imageRef) {
      const raw = `[${imageRef}]`;
      chips.push(imageRef);
      if (anchorNode && node.contains(anchorNode)) anchorOffset = text.length + raw.length;
      if (focusNode && node.contains(focusNode)) focusOffset = text.length + raw.length;
      text += raw;
      return;
    }

    if (node.tagName === "BR") {
      const isTrailingSentinel =
        node === root.lastChild && (text.length === 0 || text.endsWith("\n"));
      if (!isTrailingSentinel) text += "\n";
      return;
    }

    if (node !== root && isBlockTag(node.tagName) && text.length > 0 && !text.endsWith("\n")) {
      text += "\n";
    }

    const children = node.childNodes;
    for (let i = 0; i < children.length; i += 1) {
      if (node === anchorNode && anchorRaw === i) anchorOffset = text.length;
      if (node === focusNode && focusRaw === i) focusOffset = text.length;
      const child = children[i];
      if (child) walk(child);
    }
    if (node === anchorNode && anchorRaw === children.length) anchorOffset = text.length;
    if (node === focusNode && focusRaw === children.length) focusOffset = text.length;
  }

  walk(root);

  const anchor: number | null = anchorOffset;
  const focus: number | null = focusOffset;
  const hasSelection = anchor !== null && focus !== null;
  const start = hasSelection ? Math.min(anchor, focus) : text.length;
  const end = hasSelection ? Math.max(anchor, focus) : text.length;
  return { text, start, end, hasSelection, chipSig: chips.join("\0") };
}

/** Rebuilds the contenteditable composer DOM with inline non-editable image reference chips. */
function renderEditorDom(
  root: HTMLElement,
  draft: string,
  attachedLabels: ReadonlySet<string>,
): void {
  const tokens = tokenizeImageRefs(draft, attachedLabels);
  const fragment = document.createDocumentFragment();

  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i];
    if (!token) continue;
    if (token.kind === "text") {
      fragment.appendChild(document.createTextNode(token.text));
      continue;
    }
    const chip = document.createElement("span");
    chip.className = "bs-image-ref";
    chip.contentEditable = "false";
    chip.dataset.imageRef = token.label;
    chip.setAttribute("role", "button");
    chip.title = `Preview ${token.label}`;
    chip.textContent = token.label;
    fragment.appendChild(chip);

    // Keep an editable text node after a trailing chip or between adjacent chips so WebKit
    // always lets the user place the caret and type immediately after the chip.
    const next = tokens[i + 1];
    if (!next || next.kind === "image") {
      fragment.appendChild(document.createTextNode(ZWSP));
    }
  }

  if (draft.endsWith("\n")) {
    fragment.appendChild(document.createElement("br"));
  }

  root.replaceChildren(fragment);
}

function resolveDomPoint(root: HTMLElement, target: number): { node: Node; offset: number } {
  let pos = 0;
  const children = Array.from(root.childNodes);
  for (let i = 0; i < children.length; i += 1) {
    const child = children[i];
    if (!child) continue;
    if (child.nodeType === Node.TEXT_NODE) {
      const data = child.textContent ?? "";
      const cleanLen = stripZwsp(data).length;
      if (cleanLen === 0 && data === ZWSP) {
        if (target <= pos) return { node: child, offset: 1 };
        continue;
      }
      if (target <= pos + cleanLen) {
        return { node: child, offset: rawIndexForCleanOffset(data, target - pos) };
      }
      pos += cleanLen;
    } else if (child instanceof HTMLElement && child.dataset.imageRef) {
      const rawLen = child.dataset.imageRef.length + 2;
      if (target <= pos) return { node: root, offset: i };
      if (target <= pos + rawLen) {
        const next = children[i + 1];
        if (next && next.nodeType === Node.TEXT_NODE) {
          const nextData = next.textContent ?? "";
          return { node: next, offset: nextData.startsWith(ZWSP) ? 1 : 0 };
        }
        return { node: root, offset: i + 1 };
      }
      pos += rawLen;
    } else if (child instanceof HTMLElement && child.tagName === "BR") {
      if (target <= pos) return { node: root, offset: i };
      pos += 1;
    }
  }
  return { node: root, offset: children.length };
}

function restoreEditorSelection(root: HTMLElement, start: number, end: number): void {
  const sel = typeof window !== "undefined" ? window.getSelection() : null;
  if (!sel) return;
  const from = resolveDomPoint(root, start);
  const to = end === start ? from : resolveDomPoint(root, end);
  const range = document.createRange();
  range.setStart(from.node, from.offset);
  range.setEnd(to.node, to.offset);
  sel.removeAllRanges();
  sel.addRange(range);
}

/**
 * The message box at the bottom of the chat pane, with `@bot` autocomplete, the `/` command
 * popup, pasted image thumbnails, and inline clickable image references.
 */
export function Composer(props: ComposerProps): ReactNode {
  const { mode, recipient, draft, inputRef, steerable, delivery } = props;
  const bots = useWorld().getBots(props.projectId);
  const steering = steerable && delivery === "steer";
  const mentions = mentionSuggestions(bots, draft);
  const images = props.images ?? [];
  const attachedLabels = useMemo(() => new Set(images.map((image) => image.label)), [images]);

  // Where the caret goes after `[image N]` tokens, newlines, completions, or external path inserts.
  const pendingCaret = useRef<number | null>(null);
  const selectionRef = useRef<{ start: number; end: number }>({
    start: draft.length,
    end: draft.length,
  });
  const composingRef = useRef(false);
  const lastInsertId = useRef<number | null>(null);
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const onDraftChangeRef = useRef(props.onDraftChange);
  onDraftChangeRef.current = props.onDraftChange;

  // Lightbox preview for a pasted image (opened from its thumbnail or its inline text reference).
  const [preview, setPreview] = useState<{ image: DraftImage; src: string } | null>(null);
  const previewReqRef = useRef(0);

  useEffect(() => {
    if (!preview) return;
    if (!images.some((image) => image.key === preview.image.key)) {
      setPreview(null);
    }
  }, [images, preview]);

  function openImagePreview(image: DraftImage): void {
    const req = ++previewReqRef.current;
    if (image.url) {
      setPreview({ image, src: image.url });
      return;
    }
    void readAsDataUrl(image.file).then(
      (src) => {
        if (previewReqRef.current === req && src) {
          setPreview({ image, src });
        }
      },
      () => {},
    );
  }

  function closeImagePreview(): void {
    previewReqRef.current += 1;
    setPreview(null);
  }

  function currentSelection(): { start: number; end: number } {
    const input = inputRef.current;
    if (input) {
      const state = readEditorState(input);
      if (state.hasSelection) {
        selectionRef.current = { start: state.start, end: state.end };
        return selectionRef.current;
      }
    }
    const len = draftRef.current.length;
    return {
      start: Math.min(selectionRef.current.start, len),
      end: Math.min(selectionRef.current.end, len),
    };
  }

  useEffect(() => {
    const insert = props.pendingInsert;
    if (!insert || !insert.text || insert.id === lastInsertId.current) return;
    lastInsertId.current = insert.id;
    const input = inputRef.current;
    const current = draftRef.current;
    const { start, end } = currentSelection();
    const next = insertAtSelection(current, start, end, insert.text);
    pendingCaret.current = next.caret;
    selectionRef.current = { start: next.caret, end: next.caret };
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
    if (!input || composingRef.current) return;
    const domState = readEditorState(input);
    const desiredChipSig = tokenizeImageRefs(draft, attachedLabels)
      .filter((t): t is Extract<typeof t, { kind: "image" }> => t.kind === "image")
      .map((t) => t.label)
      .join("\0");

    const needsRebuild = domState.text !== draft || domState.chipSig !== desiredChipSig;
    if (needsRebuild) {
      const targetStart = pendingCaret.current ?? (domState.hasSelection ? domState.start : draft.length);
      const targetEnd = pendingCaret.current ?? (domState.hasSelection ? domState.end : draft.length);
      renderEditorDom(input, draft, attachedLabels);
      const clampedStart = Math.max(0, Math.min(targetStart, draft.length));
      const clampedEnd = Math.max(clampedStart, Math.min(targetEnd, draft.length));
      selectionRef.current = { start: clampedStart, end: clampedEnd };
      if (pendingCaret.current !== null || document.activeElement === input) {
        restoreEditorSelection(input, clampedStart, clampedEnd);
      }
      pendingCaret.current = null;
    } else if (pendingCaret.current !== null) {
      const clamped = Math.max(0, Math.min(pendingCaret.current, draft.length));
      selectionRef.current = { start: clamped, end: clamped };
      restoreEditorSelection(input, clamped, clamped);
      pendingCaret.current = null;
    }
  }, [draft, attachedLabels, inputRef]);

  /** Attaches `files` and puts their `[image N]` tokens in place of the selection. */
  function attach(files: File[]): void {
    const labels = props.onAddImages?.(files) ?? [];
    if (labels.length === 0) return;
    const input = inputRef.current;
    const { start, end } = currentSelection();
    const tokens = labels.map((label) => `[${label}]`).join(" ");
    const next = insertAtSelection(draft, start, end, tokens);
    pendingCaret.current = next.caret;
    selectionRef.current = { start: next.caret, end: next.caret };
    setCaret(next.caret);
    props.onDraftChange(next.text);
    input?.focus();
  }

  function onPaste(ev: ClipboardEvent<HTMLDivElement>): void {
    const plainText = ev.clipboardData.getData("text/plain");
    // Text wins: an app that copies text often adds a picture of it. Insert as plain text so
    // rich HTML formatting never enters the composer.
    if (plainText) {
      ev.preventDefault();
      const normalized = plainText.replace(/\r\n?/g, "\n");
      const { start, end } = currentSelection();
      const next = `${draft.slice(0, start)}${normalized}${draft.slice(end)}`;
      const nextCaret = start + normalized.length;
      pendingCaret.current = nextCaret;
      selectionRef.current = { start: nextCaret, end: nextCaret };
      onDraftInput(next, nextCaret);
      return;
    }
    if (!props.onAddImages) return;
    const files = imageFilesOf(ev.clipboardData);
    if (files.length === 0) return;
    ev.preventDefault();
    attach(files);
  }

  function onCopy(ev: ClipboardEvent<HTMLDivElement>): void {
    const sel = typeof window !== "undefined" ? window.getSelection() : null;
    const selected = sel?.toString() ?? "";
    if (!selected.includes(ZWSP)) return;
    ev.preventDefault();
    ev.clipboardData.setData("text/plain", stripZwsp(selected));
  }

  function mention(bot: WorldBot): void {
    const next = insertMention(draft, bot);
    pendingCaret.current = next.length;
    selectionRef.current = { start: next.length, end: next.length };
    setCaret(next.length);
    props.onDraftChange(next);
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

  function onEditorInput(): void {
    if (composingRef.current) return;
    const input = inputRef.current;
    if (!input) return;
    const state = readEditorState(input);
    const nextCaret = state.hasSelection ? state.start : state.text.length;
    selectionRef.current = { start: nextCaret, end: state.hasSelection ? state.end : nextCaret };
    onDraftInput(state.text, nextCaret);
  }

  function syncSelectionFromDom(): void {
    const input = inputRef.current;
    if (!input || pendingCaret.current !== null) return;
    const state = readEditorState(input);
    if (!state.hasSelection) return;
    selectionRef.current = { start: state.start, end: state.end };
    setCaret(state.start);
  }

  function onEditorMouseDown(ev: MouseEvent<HTMLDivElement>): void {
    const target = ev.target instanceof HTMLElement ? ev.target.closest<HTMLElement>("[data-image-ref]") : null;
    if (target) {
      ev.preventDefault();
    }
  }

  function onEditorClick(ev: MouseEvent<HTMLDivElement>): void {
    const target = ev.target instanceof HTMLElement ? ev.target.closest<HTMLElement>("[data-image-ref]") : null;
    if (target?.dataset.imageRef) {
      ev.preventDefault();
      ev.stopPropagation();
      const image = images.find((item) => item.label === target.dataset.imageRef);
      if (image) openImagePreview(image);
      return;
    }
    syncSelectionFromDom();
  }

  /** Puts `value` in the draft with the caret at its end. */
  function replaceDraft(value: string): void {
    pendingCaret.current = value.length;
    selectionRef.current = { start: value.length, end: value.length };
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
  function onMenuKey(ev: KeyboardEvent<HTMLDivElement>): boolean {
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

  function onKeyDown(ev: KeyboardEvent<HTMLDivElement>): void {
    if (ev.nativeEvent.isComposing || composingRef.current) return;
    if (menuOpen && onMenuKey(ev)) {
      ev.preventDefault();
      // Esc closes the popup only, not a drawer or dialog around the pane.
      ev.stopPropagation();
      return;
    }

    const plain = !ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey;
    if (plain && (ev.key === "Backspace" || ev.key === "Delete" || ev.key === "ArrowLeft" || ev.key === "ArrowRight")) {
      const { start, end } = currentSelection();
      if (start === end && attachedLabels.size > 0) {
        const tokens = tokenizeImageRefs(draft, attachedLabels);
        if (ev.key === "Backspace") {
          const prevChip = tokens.find((t) => t.kind === "image" && t.end === start);
          if (prevChip) {
            ev.preventDefault();
            const next = `${draft.slice(0, prevChip.start)}${draft.slice(prevChip.end)}`;
            pendingCaret.current = prevChip.start;
            selectionRef.current = { start: prevChip.start, end: prevChip.start };
            onDraftInput(next, prevChip.start);
            return;
          }
        } else if (ev.key === "Delete") {
          const nextChip = tokens.find((t) => t.kind === "image" && t.start === start);
          if (nextChip) {
            ev.preventDefault();
            const next = `${draft.slice(0, nextChip.start)}${draft.slice(nextChip.end)}`;
            pendingCaret.current = nextChip.start;
            selectionRef.current = { start: nextChip.start, end: nextChip.start };
            onDraftInput(next, nextChip.start);
            return;
          }
        } else if (ev.key === "ArrowLeft") {
          const prevChip = tokens.find((t) => t.kind === "image" && t.end === start);
          if (prevChip && inputRef.current) {
            ev.preventDefault();
            selectionRef.current = { start: prevChip.start, end: prevChip.start };
            setCaret(prevChip.start);
            restoreEditorSelection(inputRef.current, prevChip.start, prevChip.start);
            return;
          }
        } else if (ev.key === "ArrowRight") {
          const nextChip = tokens.find((t) => t.kind === "image" && t.start === start);
          if (nextChip && inputRef.current) {
            ev.preventDefault();
            selectionRef.current = { start: nextChip.end, end: nextChip.end };
            setCaret(nextChip.end);
            restoreEditorSelection(inputRef.current, nextChip.end, nextChip.end);
            return;
          }
        }
      }
    }

    if (ev.key !== "Enter") return;
    if (ev.metaKey || ev.ctrlKey) {
      ev.preventDefault();
      props.onSpawnTask?.();
    } else if (ev.shiftKey) {
      ev.preventDefault();
      const { start, end } = currentSelection();
      const next = `${draft.slice(0, start)}\n${draft.slice(end)}`;
      const nextCaret = start + 1;
      pendingCaret.current = nextCaret;
      selectionRef.current = { start: nextCaret, end: nextCaret };
      onDraftInput(next, nextCaret);
    } else {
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
              {images.map((image) => {
                const desc = describeDraftImage(image);
                return (
                  <div
                    key={image.key}
                    className="bs-composer-thumb"
                    data-attachment-label={image.label}
                  >
                    <button
                      type="button"
                      className="bs-composer-thumb-preview"
                      data-action="preview-attachment"
                      aria-label={`Preview ${desc}`}
                      title={desc}
                      onClick={() => openImagePreview(image)}
                    >
                      {image.url ? (
                        <img src={image.url} alt={image.label} />
                      ) : (
                        <span className="bs-composer-thumb-fallback" aria-hidden="true" />
                      )}
                      <span className="bs-composer-thumb-label">{image.label}</span>
                    </button>
                    <button
                      type="button"
                      className="bs-composer-thumb-remove"
                      data-action="remove-attachment"
                      aria-label={`Remove ${image.label}`}
                      title={`Remove ${image.label}`}
                      onClick={() => props.onRemoveImage?.(image.key)}
                    >
                      ✕
                    </button>
                  </div>
                );
              })}
            </div>
          )}
          <div className="bs-composer-input-wrap">
            {draft.length === 0 && (
              <span className="bs-composer-placeholder" aria-hidden="true">
                {placeholder}
              </span>
            )}
            <div
              ref={inputRef}
              className="bs-composer-input"
              contentEditable
              suppressContentEditableWarning
              role="textbox"
              aria-multiline="true"
              aria-label={placeholder}
              aria-autocomplete={commands.length > 0 ? "list" : undefined}
              aria-controls={menuOpen ? menuId : undefined}
              aria-activedescendant={menuOpen ? slashOptionId(menuId, active) : undefined}
              data-field="chat-input"
              data-placeholder={placeholder}
              onInput={onEditorInput}
              onCompositionStart={() => {
                composingRef.current = true;
              }}
              onCompositionEnd={() => {
                composingRef.current = false;
                onEditorInput();
              }}
              onKeyDown={onKeyDown}
              onKeyUp={syncSelectionFromDom}
              onMouseDown={onEditorMouseDown}
              onClick={onEditorClick}
              onFocus={() => {
                setBlurred(false);
                syncSelectionFromDom();
              }}
              onBlur={() => setBlurred(true)}
              onPaste={onPaste}
              onCopy={onCopy}
            />
          </div>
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
      {preview && (
        <ImageOverlay
          src={preview.src}
          alt={preview.image.label}
          caption={describeDraftImage(preview.image)}
          onClose={closeImagePreview}
        />
      )}
    </div>
  );
}
