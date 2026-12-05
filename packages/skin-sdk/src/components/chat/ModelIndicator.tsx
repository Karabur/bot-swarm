import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { BotModelOptions } from "../../types.js";
import { ProviderLogo } from "../../ui/Icon.js";
import { ModelMenu } from "./ModelMenu.js";
import { modelIndicatorParts, type ModelPick } from "./model-options.js";
import { useDismiss } from "../../hooks/useDismiss.js";

export interface ModelIndicatorProps {
  /** What the Bot runs and can run. */
  options: BotModelOptions;
  /** The chat pane. The popover goes into it and is placed against it. */
  container: HTMLElement | null;
  /** The popover opened. The options can be older than what the host has now. */
  onOpen: () => void;
  /** Saves the user's choice. Resolves to what the Bot runs after the save. */
  onPick: (choice: ModelPick) => Promise<BotModelOptions | null>;
}

interface MenuPlace {
  right: number;
  bottom: number;
}

/** Above the indicator, inside the pane. */
function placeAbove(pane: HTMLElement, indicator: HTMLElement, menu: HTMLElement): MenuPlace {
  const paneBox = pane.getBoundingClientRect();
  const anchor = indicator.getBoundingClientRect();
  // Its right edge is the indicator's; in a narrow pane it moves right to stay inside.
  const room = paneBox.width - menu.offsetWidth - 8;
  const right = Math.min(paneBox.right - anchor.right, room);
  return {
    right: Math.max(8, Math.round(right)),
    bottom: Math.max(8, Math.round(paneBox.bottom - anchor.top + 6)),
  };
}

/**
 * The model selector of the chat composer: a small button that shows what the Bot runs
 * (provider, model, reasoning level) and opens the popover to change it.
 */
export function ModelIndicator({ options, container, onOpen, onPick }: ModelIndicatorProps): ReactNode {
  const [open, setOpen] = useState(false);
  const [place, setPlace] = useState<MenuPlace>();
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const parts = modelIndicatorParts(options);

  function close(): void {
    // Focus goes back to where the popover came from, unless it went elsewhere already.
    const focused = document.activeElement;
    if (!focused || focused === document.body || menuRef.current?.contains(focused)) {
      buttonRef.current?.focus();
    }
    setOpen(false);
  }

  function toggle(): void {
    if (open) {
      close();
      return;
    }
    setOpen(true);
    // The list of installed CLIs and the Bot's settings can have changed since the first read.
    onOpen();
  }

  // A press on the indicator is not "outside": its click closes the popover.
  useDismiss(open, [menuRef, buttonRef], close);

  // The indicator moves when the composer grows, so the place is measured after every render.
  useLayoutEffect(() => {
    const button = buttonRef.current;
    const menu = menuRef.current;
    if (!open || !container || !button || !menu) return;
    const next = placeAbove(container, button, menu);
    setPlace((prev) => (prev?.right === next.right && prev.bottom === next.bottom ? prev : next));
  });

  return (
    <>
      <button
        ref={buttonRef}
        type="button"
        className="bs-model-indicator"
        data-action="open-model-menu"
        aria-haspopup="dialog"
        aria-expanded={open}
        title={parts.title}
        aria-label={parts.title}
        onClick={toggle}
      >
        <ProviderLogo providerId={parts.providerId} className="bs-model-icon" />
        <span className="bs-model-indicator-name">{parts.model}</span>
        {parts.effort && <span className="bs-model-indicator-effort">{parts.effort}</span>}
      </button>
      {open &&
        container &&
        createPortal(
          <ModelMenu ref={menuRef} options={options} onPick={onPick} style={place} />,
          container,
        )}
    </>
  );
}
