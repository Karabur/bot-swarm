// The Classic Dashboard skin (T7.1): `packages/bundled/skin-classic-dashboard`.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ClassicDashboard } from "../../bundled/skin-classic-dashboard/ClassicDashboard.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

function mountDashboard(sdk: TestSdk = createTestSdk()) {
  sdk.transport.onInvoke("catalog_list", () => []);
  sdk.transport.onInvoke("package_list_all", () => []);
  sdk.transport.onInvoke("bot_read_workspace", (args) => ({
    bot_id: String(args?.bot_id),
    soul_md: "# Soul",
    agents_md: "# Agents",
    bot_toml: 'name = "Main"\n',
    recent_memories: [],
  }));
  const view = renderWithSdk(<ClassicDashboard />, sdk);
  return {
    ...view,
    sdk,
    click: (selector: string) => fireEvent.click(need(view.container, selector)),
    /** The kind of the open drawer panel, or null. */
    drawerKind: () =>
      view.container
        .querySelector('[data-testid="drawer-backdrop"]')
        ?.getAttribute("data-drawer-kind") ?? null,
  };
}

describe("skin-classic-dashboard", () => {
  it("shows the SDK panels in a three-column shell", () => {
    const { container } = mountDashboard();
    for (const panel of [".bs-switcher", ".bs-roster", ".bs-chat-pane", ".bs-rail"]) {
      expect(container.querySelector(panel), panel).toBeTruthy();
    }
    // The shell grid has 3 columns; a 4th child wraps into a second row and shortens the panes.
    expect(need(container, ".dash-shell").children.length).toBe(3);
  });

  it("opens the drawer panels from the footer, the roster and the Tasks rail", () => {
    const view = mountDashboard();
    view.click('[data-action="open-workflows"]');
    expect(view.drawerKind()).toBe("workflow_launcher");
    view.click('[data-action="open-context"]');
    expect(view.drawerKind()).toBe("context_manager");
    view.click('[data-action="open-packages"]');
    expect(view.drawerKind()).toBe("package_manager");

    // Settings opens the Core-owned window; the skin does not render settings itself.
    expect(callsOf(view.sdk, "settings_open_window")).toHaveLength(0);
    view.click('[data-action="open-settings"]');
    expect(callsOf(view.sdk, "settings_open_window")).toHaveLength(1);
    expect(view.drawerKind()).toBe("package_manager");

    // The Bot editor is reachable from the edit button of a roster row.
    view.click('.dash-sidebar [data-edit-bot="bot_main"]');
    expect(view.drawerKind()).toBe("bot_editor");

    view.click('.dash-tasks-drawer [data-session-id="sess_task_1"]');
    expect(view.drawerKind()).toBe("session_inspector");

    view.click('[data-action="toggle-create"]');
    expect(view.drawerKind()).toBe("project_create");
  });

  it("has one footer row of four icon buttons, each with a name", () => {
    const { container } = mountDashboard();
    const buttons = Array.from(
      container.querySelectorAll<HTMLButtonElement>(".dash-sidebar-footer > button"),
    );
    expect(buttons.map((b) => b.dataset.action)).toEqual([
      "open-settings",
      "open-workflows",
      "open-context",
      "open-packages",
    ]);
    for (const button of buttons) {
      expect(button.querySelector("svg")).toBeTruthy();
      expect(button.textContent).toBe("");
      expect(button.getAttribute("aria-label")).toBe(button.title);
      expect(button.title.length).toBeGreaterThan(0);
    }
  });

  it("opens the chat of the clicked Bot, and the group chat", () => {
    const view = mountDashboard();
    const selected = (selector: string): string | null =>
      need(view.container, selector).getAttribute("data-selected");
    expect(selected('[data-bot-id="bot_main"]')).toBe("true");

    view.click('[data-bot-id="bot_reviewer"]');
    expect(selected('[data-bot-id="bot_reviewer"]')).toBe("true");
    expect(selected('[data-bot-id="bot_main"]')).toBe("false");

    view.click('[data-action="select-group-chat"]');
    expect(selected('[data-action="select-group-chat"]')).toBe("true");
    expect(selected('[data-bot-id="bot_reviewer"]')).toBe("false");
  });

  it("opens chats with ⌘0 and ⌘1 to ⌘9", () => {
    const view = mountDashboard();
    const selected = (selector: string): string | null =>
      need(view.container, selector).getAttribute("data-selected");

    fireEvent.keyDown(window, { key: "2", metaKey: true });
    expect(selected('[data-bot-id="bot_reviewer"]')).toBe("true");
    fireEvent.keyDown(window, { key: "0", metaKey: true });
    expect(selected('[data-action="select-group-chat"]')).toBe("true");
    fireEvent.keyDown(window, { key: "1", ctrlKey: true });
    expect(selected('[data-bot-id="bot_main"]')).toBe("true");
    // No Bot 9, and no shortcut without ⌘.
    fireEvent.keyDown(window, { key: "9", metaKey: true });
    fireEvent.keyDown(window, { key: "2" });
    expect(selected('[data-bot-id="bot_main"]')).toBe("true");
  });

  it("shows the Tasks rail when there are Tasks, and lets the user pin it", () => {
    const view = mountDashboard();
    const pill = need<HTMLButtonElement>(view.container, '[data-action="toggle-tasks-rail"]');
    const rail = need(view.container, ".dash-tasks-drawer");
    // bot_main has one background Task in the sample World.
    expect(pill.textContent).toBe("Tasks · 1");
    expect(rail.getAttribute("data-collapsed")).toBe("false");

    // The Reviewer has none: the rail closes by itself.
    view.click('[data-bot-id="bot_reviewer"]');
    expect(pill.textContent).toBe("Tasks");
    expect(rail.getAttribute("data-collapsed")).toBe("true");

    fireEvent.click(pill);
    expect(rail.getAttribute("data-collapsed")).toBe("false");
    expect(pill.getAttribute("data-active")).toBe("true");
    fireEvent.click(pill);
    expect(rail.getAttribute("data-collapsed")).toBe("true");
  });

  it("picks the first Project and Bot when the World arrives", async () => {
    const sdk = createTestSdk();
    act(() =>
      sdk.store.loadSnapshot({ ...createSampleSnapshot(), projects: [], bots: [], sessions: [] }),
    );
    const view = mountDashboard(sdk);
    expect(view.container.querySelector("[data-bot-id]")).toBeNull();

    act(() => sdk.store.loadSnapshot(createSampleSnapshot()));
    await waitFor(() =>
      expect(
        need(view.container, '[data-bot-id="bot_main"]').getAttribute("data-selected"),
      ).toBe("true"),
    );
  });
});
