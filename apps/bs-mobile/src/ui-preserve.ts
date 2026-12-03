/**
 * Keeps focus, caret and scroll positions across an `innerHTML` repaint (review-3 U15).
 *
 * An element is found again by its path from the host: each step is the tag plus its `id`,
 * `name` and `data-*` attributes, and its index among siblings with the same signature. Views
 * mark inputs and cards with stable `data-*` ids, so the same input is found after a repaint.
 */

type Path = string[];

interface FocusState {
  path: Path;
  selectionStart: number | null;
  selectionEnd: number | null;
  selectionDirection: "forward" | "backward" | "none" | null;
}

interface ScrollState {
  path: Path;
  top: number;
  left: number;
}

export interface UiState {
  focus: FocusState | null;
  scroll: ScrollState[];
  outerScroll: Array<{ el: HTMLElement; top: number; left: number }>;
}

function signature(el: Element): string {
  const parts = [el.tagName.toLowerCase()];
  for (const attr of Array.from(el.attributes)) {
    if (attr.name === "id" || attr.name === "name" || attr.name.startsWith("data-")) {
      parts.push(`${attr.name}=${attr.value}`);
    }
  }
  return parts.join("|");
}

function pathOf(el: Element, root: Element): Path | null {
  const path: string[] = [];
  let cur: Element = el;
  while (cur !== root) {
    const parent = cur.parentElement;
    if (!parent) {
      return null;
    }
    const sig = signature(cur);
    let index = 0;
    for (const sib of Array.from(parent.children)) {
      if (sib === cur) {
        break;
      }
      if (signature(sib) === sig) {
        index += 1;
      }
    }
    path.push(`${index}#${sig}`);
    cur = parent;
  }
  return path.reverse();
}

function resolvePath(root: Element, path: Path): Element | null {
  let cur: Element = root;
  for (const step of path) {
    const hash = step.indexOf("#");
    const index = Number(step.slice(0, hash));
    const sig = step.slice(hash + 1);
    let seen = 0;
    let found: Element | null = null;
    for (const child of Array.from(cur.children)) {
      if (signature(child) === sig) {
        if (seen === index) {
          found = child;
          break;
        }
        seen += 1;
      }
    }
    if (!found) {
      return null;
    }
    cur = found;
  }
  return cur;
}

function isTextField(el: Element): el is HTMLInputElement | HTMLTextAreaElement {
  return el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement;
}

/** Records focus, caret and scroll inside `host`, and the scroll of `outer` containers. */
export function captureUiState(host: HTMLElement, outer: HTMLElement[] = []): UiState {
  let focus: FocusState | null = null;
  const active = host.ownerDocument.activeElement;
  if (active && active !== host && host.contains(active)) {
    const path = pathOf(active, host);
    if (path) {
      let selectionStart: number | null = null;
      let selectionEnd: number | null = null;
      let selectionDirection: FocusState["selectionDirection"] = null;
      if (isTextField(active)) {
        try {
          selectionStart = active.selectionStart;
          selectionEnd = active.selectionEnd;
          selectionDirection = active.selectionDirection;
        } catch {
          // Inputs such as checkboxes have no selection.
        }
      }
      focus = { path, selectionStart, selectionEnd, selectionDirection };
    }
  }

  const scroll: ScrollState[] = [];
  for (const el of Array.from(host.querySelectorAll<HTMLElement>("*"))) {
    if (el.scrollTop !== 0 || el.scrollLeft !== 0) {
      const path = pathOf(el, host);
      if (path) {
        scroll.push({ path, top: el.scrollTop, left: el.scrollLeft });
      }
    }
  }

  const outerScroll = outer.map((el) => ({ el, top: el.scrollTop, left: el.scrollLeft }));
  return { focus, scroll, outerScroll };
}

/** Puts back what `captureUiState` recorded, for the elements that still exist. */
export function restoreUiState(host: HTMLElement, state: UiState): void {
  for (const entry of state.scroll) {
    const el = resolvePath(host, entry.path) as HTMLElement | null;
    if (el) {
      el.scrollTop = entry.top;
      el.scrollLeft = entry.left;
    }
  }
  for (const entry of state.outerScroll) {
    if (entry.el.scrollTop !== entry.top) {
      entry.el.scrollTop = entry.top;
    }
    if (entry.el.scrollLeft !== entry.left) {
      entry.el.scrollLeft = entry.left;
    }
  }

  const focus = state.focus;
  if (!focus) {
    return;
  }
  const el = resolvePath(host, focus.path) as HTMLElement | null;
  if (!el || typeof el.focus !== "function") {
    return;
  }
  if (host.ownerDocument.activeElement !== el) {
    el.focus({ preventScroll: true });
  }
  if (isTextField(el) && focus.selectionStart !== null && focus.selectionEnd !== null) {
    try {
      const len = el.value.length;
      el.setSelectionRange(
        Math.min(focus.selectionStart, len),
        Math.min(focus.selectionEnd, len),
        focus.selectionDirection ?? undefined,
      );
    } catch {
      // Inputs such as checkboxes have no selection.
    }
  }
}

/** Runs `paint` (which replaces content inside `host`) and keeps focus, caret and scroll. */
export function repaintPreservingUi(
  host: HTMLElement,
  paint: () => void,
  outer: HTMLElement[] = [],
): void {
  const state = captureUiState(host, outer);
  paint();
  restoreUiState(host, state);
}
