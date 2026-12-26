import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import { useDismiss } from "../../hooks/useDismiss.js";
import { useSkinClient } from "../../sdk-context.js";
import type { BotId, BotModelOptions, ProjectId } from "../../types.js";
import { ProviderLogo } from "../../ui/Icon.js";
import { ModelMenu } from "./ModelMenu.js";
import "./ModelPicker.css";
import { modelIndicatorParts, type ModelPick } from "./model-options.js";

export interface ModelPickerProps {
  /** The Bot whose model shows. Without a Bot (a group chat) nothing shows. */
  botId?: BotId;
  projectId?: ProjectId;
  /** The pane that holds the composer. When given, the popover goes into it and is placed against it. */
  containerRef?: RefObject<HTMLDivElement | null>;
}

interface MenuPlace {
  right: number;
  bottom: number;
}

function placeAbove(pane: HTMLElement, indicator: HTMLElement, menu: HTMLElement): MenuPlace {
  const paneBox = pane.getBoundingClientRect();
  const anchor = indicator.getBoundingClientRect();
  const room = paneBox.width - menu.offsetWidth - 8;
  const right = Math.min(paneBox.right - anchor.right, room);
  return {
    right: Math.max(8, Math.round(right)),
    bottom: Math.max(8, Math.round(paneBox.bottom - anchor.top + 6)),
  };
}

function placeAboveViewport(indicator: HTMLElement, menu: HTMLElement): MenuPlace {
  const anchor = indicator.getBoundingClientRect();
  const room = window.innerWidth - menu.offsetWidth - 8;
  const right = Math.min(window.innerWidth - anchor.right, room);
  return {
    right: Math.max(8, Math.round(right)),
    bottom: Math.max(8, Math.round(window.innerHeight - anchor.top + 6)),
  };
}

/**
 * Shows what a Bot runs and lets the user change it. Nothing shows until the host has
 * answered, and when it has nothing to say about the Bot.
 */
export function ModelPicker({ botId, projectId, containerRef }: ModelPickerProps): ReactNode {
  const client = useSkinClient();
  const subject = botId ? JSON.stringify([projectId ?? null, botId]) : null;
  const [known, setKnown] = useState<Record<string, BotModelOptions | null>>({});
  const [reads, setReads] = useState(0);

  useEffect(() => {
    let stopped = false;
    let unlisten: (() => void) | null = null;
    void client
      .onModelsUpdated(() => {
        if (!stopped) setReads((n) => n + 1);
      })
      .then((stop) => {
        if (stopped) stop();
        else unlisten = stop;
      })
      .catch(() => {});
    return () => {
      stopped = true;
      unlisten?.();
    };
  }, [client]);

  useEffect(() => {
    if (!botId || !subject) return;
    let cancelled = false;
    client.bot_model_options({ bot_id: botId, project_id: projectId ?? null }).then(
      (options) => {
        if (!cancelled) setKnown((prev) => ({ ...prev, [subject]: options ?? null }));
      },
      () => {},
    );
    return () => {
      cancelled = true;
    };
  }, [client, botId, projectId, subject, reads]);

  async function save(choice: ModelPick): Promise<BotModelOptions | null> {
    if (!botId || !subject) return null;
    const options = await client.bot_set_model({
      bot_id: botId,
      project_id: projectId ?? null,
      provider: choice.provider,
      model: choice.model,
      effort: choice.effort,
    });
    if (options) setKnown((prev) => ({ ...prev, [subject]: options }));
    return options ?? null;
  }

  const options = subject ? (known[subject] ?? null) : null;
  if (!options) return null;
  return (
    <ModelIndicator
      key={subject}
      options={options}
      containerRef={containerRef}
      onOpen={() => setReads((n) => n + 1)}
      onPick={save}
    />
  );
}

function ModelIndicator({
  options,
  containerRef,
  onOpen,
  onPick,
}: {
  options: BotModelOptions;
  containerRef?: RefObject<HTMLDivElement | null>;
  onOpen: () => void;
  onPick: (choice: ModelPick) => Promise<BotModelOptions | null>;
}): ReactNode {
  const [open, setOpen] = useState(false);
  const [place, setPlace] = useState<MenuPlace>();
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const parts = modelIndicatorParts(options);

  function close(): void {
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
    onOpen();
  }

  useDismiss(open, [menuRef, buttonRef], close);

  useLayoutEffect(() => {
    if (!open) return;
    const container = containerRef?.current ?? null;
    const button = buttonRef.current;
    const menu = menuRef.current;
    if (!button || !menu) return;
    const update = (): void => {
      const next = container ? placeAbove(container, button, menu) : placeAboveViewport(button, menu);
      setPlace((prev) => (prev?.right === next.right && prev.bottom === next.bottom ? prev : next));
    };
    update();
    if (!container) window.addEventListener("resize", update);
    if (typeof ResizeObserver === "undefined") {
      return () => {
        if (!container) window.removeEventListener("resize", update);
      };
    }
    const observer = new ResizeObserver(update);
    if (container) observer.observe(container);
    observer.observe(button);
    return () => {
      observer.disconnect();
      if (!container) window.removeEventListener("resize", update);
    };
  }, [open, containerRef, options]);

  const container = containerRef?.current ?? null;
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
        createPortal(
          <ModelMenu
            ref={menuRef}
            options={options}
            onPick={onPick}
            className={container ? undefined : "bs-root bs-model-menu-fixed"}
            style={place}
          />,
          container ?? document.body,
        )}
    </>
  );
}
