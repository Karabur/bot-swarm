/** Names of the tab views that render into the shared view host. */
export type ViewName = "chat" | "tasks" | "approvals" | "nodes";

/** Marks `container` as showing `view`, so an action that ends later can tell if it still does. */
export function markView(container: HTMLElement, view: ViewName): void {
  container.dataset.view = view;
}

/**
 * Calls `render` only while `container` still shows `view`. An action that ends after the user
 * switched tabs must not paint its old view over the new one.
 */
export function rerenderIfShown(
  container: HTMLElement,
  view: ViewName,
  render: () => void,
): void {
  if (container.dataset.view === view) {
    render();
  }
}

/** The text of a thrown value, for an inline error line. */
export function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
