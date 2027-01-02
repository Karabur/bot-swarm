// Shared set-up for the chat pane tests: mount a <ChatPane>, change its props, type and send.
import { act, fireEvent, type RenderResult } from "@testing-library/react";
import { ChatPane, type ChatPaneProps } from "../src/components/chat/ChatPane.js";
import { callsOf, renderWithSdk, type TestSdk } from "./harness.js";

const ZWSP = "\u200B";

/** Visible text inside the rich composer (without brackets around image refs or zero-width anchors). */
export function composerText(el: HTMLElement): string {
  return (el.textContent ?? "").replaceAll(ZWSP, "");
}

/** Canonical draft string serialized from the rich composer (`[image N]` for inline image chips). */
export function composerValue(el: HTMLElement): string {
  let out = "";
  function walk(node: Node): void {
    if (node.nodeType === Node.TEXT_NODE) {
      out += (node.textContent ?? "").replaceAll(ZWSP, "");
      return;
    }
    if (!(node instanceof HTMLElement)) return;
    if (node.dataset.imageRef) {
      out += `[${node.dataset.imageRef}]`;
      return;
    }
    if (node.tagName === "BR") {
      const trailing = node === el.lastChild && (out.length === 0 || out.endsWith("\n"));
      if (!trailing) out += "\n";
      return;
    }
    for (const child of Array.from(node.childNodes)) walk(child);
  }
  walk(el);
  return out;
}

/** Places the DOM selection inside the composer at canonical character offsets `[start, end]`. */
export function selectComposerRange(el: HTMLElement, start: number, end = start): void {
  el.focus();
  const resolve = (target: number): { node: Node; offset: number } => {
    let pos = 0;
    const children = Array.from(el.childNodes);
    for (let i = 0; i < children.length; i += 1) {
      const child = children[i]!;
      if (child.nodeType === Node.TEXT_NODE) {
        const data = child.textContent ?? "";
        const clean = data.replaceAll(ZWSP, "");
        if (target <= pos + clean.length) {
          let seen = 0;
          let idx = 0;
          while (idx < data.length && seen < target - pos) {
            if (data[idx] !== ZWSP) seen += 1;
            idx += 1;
          }
          return { node: child, offset: idx };
        }
        pos += clean.length;
      } else if (child instanceof HTMLElement && child.dataset.imageRef) {
        const rawLen = child.dataset.imageRef.length + 2;
        if (target <= pos) return { node: el, offset: i };
        if (target <= pos + rawLen) return { node: el, offset: i + 1 };
        pos += rawLen;
      }
    }
    return { node: el, offset: children.length };
  };
  const from = resolve(start);
  const to = resolve(end);
  const range = document.createRange();
  range.setStart(from.node, from.offset);
  range.setEnd(to.node, to.offset);
  const sel = window.getSelection();
  sel?.removeAllRanges();
  sel?.addRange(range);
  fireEvent.keyUp(el);
}

/** Replaces the composer text in tests and notifies React via an `input` event. */
export function typeComposer(el: HTMLElement, text: string): void {
  el.focus();
  el.textContent = text;
  const range = document.createRange();
  if (el.firstChild) {
    range.setStart(el.firstChild, text.length);
    range.setEnd(el.firstChild, text.length);
  } else {
    range.setStart(el, 0);
    range.setEnd(el, 0);
  }
  const sel = window.getSelection();
  sel?.removeAllRanges();
  sel?.addRange(range);
  fireEvent.input(el);
}

export interface MountedChat extends RenderResult {
  /** Renders the same pane again with other props (another Bot, Project or mode). */
  setProps: (props: ChatPaneProps) => void;
  input: () => HTMLDivElement;
  /** Visible text in the composer (image refs shown without braces). */
  text: () => string;
  /** Canonical serialized draft text (`[image N]` for inline image refs). */
  value: () => string;
  /** Sets the caret or selection range inside the composer. */
  select: (start: number, end?: number) => void;
  /** Puts `text` in the composer. */
  type: (text: string) => void;
  /** Puts `text` in the composer and clicks Send. */
  send: (text: string) => void;
  /** The ids of the messages on screen, in order. */
  messageIds: () => Array<string | null>;
  /** The arguments of each call of `cmd` so far. */
  callsOf: (cmd: string) => Array<Record<string, unknown> | undefined>;
}

export function mountChat(sdk: TestSdk, props: ChatPaneProps): MountedChat {
  const view = renderWithSdk(<ChatPane {...props} />, sdk);
  const { container } = view;
  const input = (): HTMLDivElement =>
    container.querySelector<HTMLDivElement>('[data-field="chat-input"]')!;
  const type = (text: string): void => {
    typeComposer(input(), text);
  };
  return {
    ...view,
    setProps: (next) => view.rerender(<ChatPane {...next} />),
    input,
    text: () => composerText(input()),
    value: () => composerValue(input()),
    select: (start, end) => selectComposerRange(input(), start, end),
    type,
    send: (text) => {
      type(text);
      fireEvent.click(container.querySelector('[data-action="send-chat"]')!);
    },
    messageIds: () =>
      Array.from(container.querySelectorAll("[data-sender-kind]")).map((m) =>
        m.getAttribute("data-msg-id"),
      ),
    callsOf: (cmd) => callsOf(sdk, cmd),
  };
}

/** Lets the answers of the mock host arrive and the pane render them. */
export async function settle(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}
