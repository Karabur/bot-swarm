import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useDrawer, type DrawerApi } from "../src/drawer/DrawerProvider.js";
import type { DrawerRequest } from "../src/drawer/drawer-request.js";
import { createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";

/** Renders a button inside the drawer provider and gives the test the drawer API. */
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
  sdk.transport.onInvoke("catalog_list", () => []);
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
  it("opens each panel in place of the last one and closes on Escape", () => {
    const view = mountDrawer(drawerSdk());
    expect(view.drawer().current).toBeNull();
    expect(view.dialog()).toBeNull();

    const requests: DrawerRequest[] = [
      { kind: "bot_chat", botId: "bot_main", projectId: "proj_acme" },
      { kind: "session_inspector", sessionId: "sess_task_1" },
      { kind: "workflow_launcher", projectId: "proj_acme" },
      { kind: "bot_editor", botId: "bot_main" },
      { kind: "context_manager", projectId: "proj_acme" },
      { kind: "package_manager" },
      { kind: "plugin_settings", pluginId: "bundled.skin-iron-hud", title: "Iron HUD settings" },
      { kind: "project_create" },
    ];
    for (const request of requests) {
      view.open(request);
      expect(view.drawer().current).toEqual(request);
      expect(
        need(view.container, '[data-testid="drawer-backdrop"]').getAttribute("data-drawer-kind"),
      ).toBe(request.kind);
    }
    expect(view.container.querySelectorAll('[role="dialog"]').length).toBe(1);

    fireEvent.keyDown(window, { key: "Escape" });
    expect(view.drawer().current).toBeNull();
    expect(view.dialog()).toBeNull();
  });

  it("shows the title of the panel, and a wide drawer for the inspector", () => {
    const view = mountDrawer(drawerSdk());
    view.open({ kind: "bot_chat", botId: "bot_main" });
    expect(need(view.container, "#bs-drawer-title").textContent).toBe("Chat · bot_main");
    expect(need(view.container, ".bs-chat-pane")).toBeTruthy();
    expect(view.dialog()?.getAttribute("data-size")).toBe("normal");

    view.open({ kind: "session_inspector", sessionId: "sess_task_1" });
    expect(need(view.container, "#bs-drawer-title").textContent).toBe("Session · sess_task_1");
    expect(view.dialog()?.getAttribute("data-size")).toBe("wide");

    view.open({ kind: "plugin_settings", pluginId: "p", title: "Iron HUD settings" });
    expect(need(view.container, "#bs-drawer-title").textContent).toBe("Iron HUD settings");
  });

  it("closes from the close button and from a click on the backdrop, not on the panel", () => {
    const view = mountDrawer(drawerSdk());
    view.open({ kind: "package_manager" });
    fireEvent.click(need(view.container, ".bs-drawer-content"));
    expect(view.dialog()).toBeTruthy();
    fireEvent.click(need(view.container, '[data-testid="drawer-backdrop"]'));
    expect(view.dialog()).toBeNull();

    view.open({ kind: "package_manager" });
    fireEvent.click(need(view.container, '[data-action="close-drawer"]'));
    expect(view.dialog()).toBeNull();
  });

  it("is a modal dialog that takes, keeps and gives back focus (review-3 U22)", () => {
    const view = mountDrawer(drawerSdk());
    const opener = need<HTMLButtonElement>(view.container, '[data-testid="opener"]');
    opener.focus();

    view.open({ kind: "package_manager" });
    const dialog = need<HTMLElement>(view.container, '[role="dialog"]');
    expect(dialog.getAttribute("aria-modal")).toBe("true");
    expect(dialog.getAttribute("aria-labelledby")).toBe("bs-drawer-title");
    // Focus moved to the dialog, which names itself by its title.
    expect(document.activeElement).toBe(dialog);

    // Close is the first control in the drawer. Shift+Tab from it wraps to the last control;
    // Tab from the last control wraps back to it.
    const closeBtn = need<HTMLButtonElement>(view.container, '[data-action="close-drawer"]');
    closeBtn.focus();
    fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
    expect(document.activeElement).not.toBe(closeBtn);
    expect(dialog.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(window, { key: "Tab" });
    expect(document.activeElement).toBe(closeBtn);

    // Focus that left the dialog comes back on the next Tab.
    opener.focus();
    fireEvent.keyDown(window, { key: "Tab" });
    expect(document.activeElement).toBe(closeBtn);

    act(() => view.drawer().close());
    expect(document.activeElement).toBe(opener);
  });

  it("asks before it closes or replaces an editor with unsaved edits (review-3 U12)", async () => {
    const view = mountDrawer(drawerSdk());
    view.open({ kind: "bot_editor", botId: "bot_main" });
    const soul = (): HTMLTextAreaElement =>
      need<HTMLTextAreaElement>(view.container, '[data-editor-tab="soul"]');
    await waitFor(() => expect(soul().value).toBe("# Soul of bot_main"));
    fireEvent.change(soul(), { target: { value: "# Edited" } });

    act(() => view.drawer().close());
    expect(view.dialog()).toBeTruthy();
    expect(need(view.container, '[data-testid="drawer-unsaved-guard"]')).toBeTruthy();
    // The editor was not mounted again (no reload wiped the edit).
    expect(soul().value).toBe("# Edited");

    fireEvent.click(need(view.container, '[data-action="keep-editing"]'));
    expect(view.container.querySelector('[data-testid="drawer-unsaved-guard"]')).toBeNull();
    expect(soul().value).toBe("# Edited");

    // Another panel waits for the same answer, then takes the place of the editor.
    view.open({ kind: "package_manager" });
    expect(view.drawer().current?.kind).toBe("bot_editor");
    fireEvent.click(need(view.container, '[data-action="discard-unsaved"]'));
    expect(view.drawer().current?.kind).toBe("package_manager");

    // The new panel is clean: it closes without a question.
    act(() => view.drawer().close());
    expect(view.dialog()).toBeNull();
  });

  it("closes the New Project popup when the dialog is done, and reports the Project", async () => {
    const sdk = drawerSdk();
    sdk.transport.onInvoke("project_save_manifest", () => ({ pending: false }));
    const onCreated = vi.fn();
    const view = mountDrawer(sdk);
    view.open({ kind: "project_create", onCreated });

    fireEvent.click(need(view.container, '[data-action="cancel-create-project"]'));
    expect(view.dialog()).toBeNull();

    view.open({ kind: "project_create", onCreated });
    fireEvent.change(need(view.container, '[data-field="new-project-name"]'), {
      target: { value: "Docs Site" },
    });
    fireEvent.click(need(view.container, '[data-action="create-project"]'));
    await waitFor(() => expect(view.dialog()).toBeNull());
    expect(onCreated).toHaveBeenCalled();
    expect(onCreated.mock.calls[0][0]).toBe("proj_docs_site");
  });

  it("gives a saved setting to the caller", async () => {
    const sdk = drawerSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "p",
      schema: { color: { type: "string", label: "Color" } },
      values: { color: "#fff" },
    }));
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const view = mountDrawer(sdk);
    view.open({ kind: "plugin_settings", pluginId: "p", onSaved });
    await waitFor(() => need(view.container, '[data-setting-input="color"]'));
    fireEvent.click(need(view.container, '[data-action="save-settings"]'));
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith({ color: "#fff" }));
  });
});
