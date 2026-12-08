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
    drawerKind: () =>
      view.container
        .querySelector('[data-testid="drawer-backdrop"]')
        ?.getAttribute("data-drawer-kind") ?? null,
  };
}

describe("skin-classic-dashboard", () => {
  it("opens drawer panels and Core settings from footer, roster, tasks rail, and project create", () => {
    const view = mountDashboard();
    view.click('[data-action="open-workflows"]');
    expect(view.drawerKind()).toBe("workflow_launcher");
    view.click('[data-action="open-context"]');
    expect(view.drawerKind()).toBe("context_manager");
    view.click('[data-action="open-packages"]');
    expect(view.drawerKind()).toBe("package_manager");

    view.click('[data-action="open-settings"]');
    expect(callsOf(view.sdk, "settings_open_window")).toHaveLength(1);
    expect(view.drawerKind()).toBe("package_manager");

    view.click('.dash-sidebar [data-edit-bot="bot_main"]');
    expect(view.drawerKind()).toBe("bot_editor");

    view.click('.dash-tasks-drawer [data-session-id="sess_task_1"]');
    expect(view.drawerKind()).toBe("session_inspector");

    view.click('[data-action="toggle-create"]');
    expect(view.drawerKind()).toBe("project_create");
  });

  it("switches Bot and group chat via clicks and ⌘0 / ⌘1..⌘9 shortcuts", () => {
    const view = mountDashboard();
    const selected = (selector: string) => need(view.container, selector).getAttribute("data-selected");
    expect(selected('[data-bot-id="bot_main"]')).toBe("true");

    view.click('[data-bot-id="bot_reviewer"]');
    expect(selected('[data-bot-id="bot_reviewer"]')).toBe("true");

    fireEvent.keyDown(window, { key: "0", metaKey: true });
    expect(selected('[data-action="select-group-chat"]')).toBe("true");

    fireEvent.keyDown(window, { key: "1", ctrlKey: true });
    expect(selected('[data-bot-id="bot_main"]')).toBe("true");

    // Out-of-range and unmodified keys do nothing.
    fireEvent.keyDown(window, { key: "9", metaKey: true });
    fireEvent.keyDown(window, { key: "2" });
    expect(selected('[data-bot-id="bot_main"]')).toBe("true");
  });

  it("auto-shows the Tasks rail when the active Bot has Tasks and allows manual pinning", () => {
    const view = mountDashboard();
    const pill = need<HTMLButtonElement>(view.container, '[data-action="toggle-tasks-rail"]');
    const rail = need(view.container, ".dash-tasks-drawer");
    expect(pill.textContent).toBe("Tasks · 1");
    expect(rail.getAttribute("data-collapsed")).toBe("false");

    view.click('[data-bot-id="bot_reviewer"]');
    expect(pill.textContent).toBe("Tasks");
    expect(rail.getAttribute("data-collapsed")).toBe("true");

    fireEvent.click(pill);
    expect(rail.getAttribute("data-collapsed")).toBe("false");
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
      expect(need(view.container, '[data-bot-id="bot_main"]').getAttribute("data-selected")).toBe("true"),
    );
  });
});
