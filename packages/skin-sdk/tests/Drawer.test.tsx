import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useDrawer, type DrawerApi } from "../src/drawer/DrawerProvider.js";
import type { DrawerRequest } from "../src/drawer/drawer-request.js";
import { createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";

function mountDrawer(sdk: TestSdk) {
  let api: DrawerApi | undefined;
  function Skin() {
    api = useDrawer();
    return <button data-testid="opener">open</button>;
  }
  const view = renderWithSdk(<Skin />, sdk);
  const drawer = (): DrawerApi => {
    if (!api) throw new Error("no drawer");
    return api;
  };
  return {
    ...view,
    drawer,
    open: (request: DrawerRequest) => act(() => drawer().open(request)),
    dialog: () => view.container.querySelector<HTMLElement>('[role="dialog"]'),
  };
}

function drawerSdk(): TestSdk {
  const sdk = createTestSdk();
  sdk.transport.onInvoke("package_list_all", () => []);
  sdk.transport.onInvoke("bot_read_workspace", (args) => ({
    bot_id: String(args?.bot_id),
    soul_md: `# Soul of ${String(args?.bot_id)}`,
    agents_md: "# Agents",
    bot_toml: 'name = "Main"\n',
    recent_memories: [],
  }));
  return sdk;
}

describe("drawer", () => {
  it("replaces the open panel, sizes wide drawers, and closes on Escape, backdrop or close button", () => {
    const view = mountDrawer(drawerSdk());
    expect(view.drawer().current).toBeNull();
    expect(view.dialog()).toBeNull();

    view.open({ kind: "package_manager" });
    expect(view.dialog()?.getAttribute("data-size")).toBe("normal");
    expect(need(view.container, "#bs-drawer-title").textContent).toBe("Packages & Overlay");

    view.open({ kind: "session_inspector", sessionId: "sess_task_1" });
    expect(view.container.querySelectorAll('[role="dialog"]').length).toBe(1);
    expect(view.dialog()?.getAttribute("data-size")).toBe("wide");
    expect(need(view.container, "#bs-drawer-title").textContent).toBe("Session · sess_task_1");

    // Clicking inside content keeps it open; Escape, backdrop, and close button dismiss it.
    fireEvent.click(need(view.container, ".bs-drawer-content"));
    expect(view.dialog()).toBeTruthy();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(view.dialog()).toBeNull();

    view.open({ kind: "package_manager" });
    fireEvent.click(need(view.container, '[data-testid="drawer-backdrop"]'));
    expect(view.dialog()).toBeNull();

    view.open({ kind: "package_manager" });
    fireEvent.click(need(view.container, '[data-action="close-drawer"]'));
    expect(view.dialog()).toBeNull();
  });

  it("traps focus inside the modal dialog and returns focus on close", () => {
    const view = mountDrawer(drawerSdk());
    const opener = need<HTMLButtonElement>(view.container, '[data-testid="opener"]');
    opener.focus();

    view.open({ kind: "package_manager" });
    const dialog = need<HTMLElement>(view.container, '[role="dialog"]');
    expect(document.activeElement).toBe(dialog);

    const closeBtn = need<HTMLButtonElement>(view.container, '[data-action="close-drawer"]');
    closeBtn.focus();
    fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
    expect(document.activeElement).not.toBe(closeBtn);
    expect(dialog.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(window, { key: "Tab" });
    expect(document.activeElement).toBe(closeBtn);

    opener.focus();
    fireEvent.keyDown(window, { key: "Tab" });
    expect(document.activeElement).toBe(closeBtn);

    act(() => view.drawer().close());
    expect(document.activeElement).toBe(opener);
  });

  it("asks before closing or replacing an editor with unsaved edits", async () => {
    const view = mountDrawer(drawerSdk());
    view.open({ kind: "bot_editor", botId: "bot_main" });
    const soul = (): HTMLTextAreaElement =>
      need<HTMLTextAreaElement>(view.container, '[data-editor-tab="soul"]');
    await waitFor(() => expect(soul().value).toBe("# Soul of bot_main"));
    fireEvent.change(soul(), { target: { value: "# Edited" } });

    act(() => view.drawer().close());
    expect(need(view.container, '[data-testid="drawer-unsaved-guard"]')).toBeTruthy();
    expect(soul().value).toBe("# Edited");

    fireEvent.click(need(view.container, '[data-action="keep-editing"]'));
    expect(view.container.querySelector('[data-testid="drawer-unsaved-guard"]')).toBeNull();
    expect(soul().value).toBe("# Edited");

    view.open({ kind: "package_manager" });
    expect(view.drawer().current?.kind).toBe("bot_editor");
    fireEvent.click(need(view.container, '[data-action="discard-unsaved"]'));
    expect(view.drawer().current?.kind).toBe("package_manager");

    act(() => view.drawer().close());
    expect(view.dialog()).toBeNull();
  });
});
