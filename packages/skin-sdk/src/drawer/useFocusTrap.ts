import { useEffect, type RefObject } from "react";

const FOCUSABLE = 'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])';

/** The elements under `root` that Tab can reach, in order. */
export function focusableElements(root: Element): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (item) => !item.hasAttribute("disabled") && !item.hidden,
  );
}

/**
 * Makes `dialogRef` a modal for the keyboard while it is on the page (review-3 U22):
 * the focus goes to the dialog, Tab and Shift+Tab stay inside it, and when the dialog goes
 * away the focus returns to the element that had it before.
 *
 * The first focus is on the dialog itself: a screen reader reads its title, and Tab moves to
 * its first control.
 */
export function useFocusTrap(dialogRef: RefObject<HTMLElement | null>): void {
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const before = document.activeElement;
    dialog.focus();

    const onKeyDown = (ev: KeyboardEvent): void => {
      if (ev.key !== "Tab") return;
      const items = focusableElements(dialog);
      const active = document.activeElement;
      const first = items.at(0);
      const last = items.at(-1);
      let target: HTMLElement | undefined;
      if (!first || !last) {
        target = dialog;
      } else if (!dialog.contains(active)) {
        target = ev.shiftKey ? last : first;
      } else if (ev.shiftKey && (active === first || active === dialog)) {
        target = last;
      } else if (!ev.shiftKey && active === last) {
        target = first;
      }
      if (target) {
        ev.preventDefault();
        target.focus();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      if (before instanceof HTMLElement && before.isConnected) before.focus();
    };
  }, [dialogRef]);
}
