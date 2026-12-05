import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { ChatMessage } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { useDismiss } from "../../hooks/useDismiss.js";

export interface MessageMenuProps {
  message: ChatMessage;
  /** The viewport point the menu opens at. */
  x: number;
  y: number;
  /** The chat pane. The menu goes into it and is placed against it. */
  container: HTMLElement;
  /** The user chose "Spin off as Task". */
  onSpinOff: (message: ChatMessage) => void;
  /** The menu closes: after a choice, on Escape, and on a press outside it. */
  onClose: () => void;
}

/** The right-click menu of a message (Spin off as Task, Copy text). */
export function MessageMenu(props: MessageMenuProps): ReactNode {
  const { message, x, y, container, onClose } = props;
  const menuRef = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<{ left: number; top: number }>();
  useDismiss(true, [menuRef], onClose);

  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;
    // Placed against the pane, kept inside it.
    const pane = container.getBoundingClientRect();
    const width = menu.offsetWidth || 180;
    const height = menu.offsetHeight || 72;
    setPlace({
      left: Math.round(Math.max(4, Math.min(x - pane.left, pane.width - width - 4))),
      top: Math.round(Math.max(4, Math.min(y - pane.top, pane.height - height - 4))),
    });
    menu.querySelector("button")?.focus();
  }, [x, y, container]);

  const item = (action: string, label: ReactNode, run: () => void): ReactNode => (
    <button
      type="button"
      className="bs-msg-menu-item"
      role="menuitem"
      data-action={action}
      data-msg-id={message.msg_id}
      onClick={() => {
        onClose();
        run();
      }}
    >
      {label}
    </button>
  );

  return createPortal(
    <div ref={menuRef} className="bs-msg-menu" role="menu" data-testid="message-menu" style={place}>
      {item(
        "spin-off-task",
        <>
          <Icon name="arrow-up-right" />
          Spin off as Task
        </>,
        () => props.onSpinOff(message),
      )}
      {item("copy-message", "Copy text", () => {
        void navigator.clipboard?.writeText(message.body).catch(() => {});
      })}
    </div>,
    container,
  );
}
