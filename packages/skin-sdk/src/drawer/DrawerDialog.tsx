import { useEffect, useRef, type ReactNode } from "react";
import { Icon } from "../ui/Icon.js";
import "./Drawer.css";
import { drawerTitle, isWideDrawer, type DrawerRequest } from "./drawer-request.js";
import { useFocusTrap } from "./useFocusTrap.js";

export interface DrawerDialogProps {
  request: DrawerRequest;
  /** True while the drawer waits for the user to discard or keep unsaved edits. */
  askDiscard: boolean;
  onDiscard: () => void;
  onKeepEditing: () => void;
  /** The user asked to close: the close button, Escape or a click on the backdrop. */
  onClose: () => void;
  /** The open panel. */
  children: ReactNode;
}

/** A centered modal popup over a dimmed window: title, close button and one SDK panel. */
export function DrawerDialog(props: DrawerDialogProps): ReactNode {
  const { request, onClose } = props;
  const dialogRef = useRef<HTMLElement>(null);
  useFocusTrap(dialogRef);

  // A menu inside the panel takes Escape first and stops it (see `useDismiss`).
  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent): void => {
      if (ev.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  return (
    <div className="bs-root bs-drawer-host">
      <div
        className="bs-backdrop"
        data-testid="drawer-backdrop"
        data-drawer-kind={request.kind}
        onClick={(ev) => {
          if (ev.target === ev.currentTarget) onClose();
        }}
      >
        <aside
          ref={dialogRef}
          className="bs-drawer"
          role="dialog"
          aria-modal="true"
          aria-labelledby="bs-drawer-title"
          data-size={isWideDrawer(request.kind) ? "wide" : "normal"}
          tabIndex={-1}
        >
          <div className="bs-header">
            <h2 className="bs-title" id="bs-drawer-title">
              {drawerTitle(request)}
            </h2>
            <button
              type="button"
              className="bs-drawer-close"
              data-action="close-drawer"
              title="Close (Esc)"
              aria-label="Close"
              onClick={onClose}
            >
              <Icon name="x" className="" />
            </button>
          </div>
          <div className="bs-drawer-guard">
            {props.askDiscard && (
              <UnsavedGuard onDiscard={props.onDiscard} onKeepEditing={props.onKeepEditing} />
            )}
          </div>
          <div className="bs-drawer-content">{props.children}</div>
        </aside>
      </div>
    </div>
  );
}

/** Asks before a close or a replace drops the unsaved edits of the open panel (review-3 U12). */
function UnsavedGuard(props: { onDiscard: () => void; onKeepEditing: () => void }): ReactNode {
  return (
    <div className="bs-row" role="alert" data-testid="drawer-unsaved-guard">
      <span>This panel has unsaved changes. Discard them?</span>
      <button type="button" className="bs-btn" data-action="discard-unsaved" onClick={props.onDiscard}>
        Discard
      </button>
      <button
        type="button"
        className="bs-btn bs-btn-primary"
        data-action="keep-editing"
        onClick={props.onKeepEditing}
      >
        Keep editing
      </button>
    </div>
  );
}
