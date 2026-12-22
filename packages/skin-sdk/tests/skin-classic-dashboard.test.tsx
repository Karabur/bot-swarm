// The Classic Dashboard skin (T7.1): `packages/bundled/skin-classic-dashboard`.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ClassicDashboard } from "../../bundled/skin-classic-dashboard/ClassicDashboard.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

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
  it("opens drawer panels and Core settings from footer, roster, side panel, and project create", () => {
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

    view.click('.dash-side-panel [data-session-id="sess_task_1"]');
    expect(view.drawerKind()).toBe("session_inspector");

    view.click('[data-action="toggle-create"]');
    expect(view.drawerKind()).toBe("project_create");
  });

  it("has no node strip in the sidebar", () => {
    const view = mountDashboard();
    expect(view.container.querySelector(".bs-node-chip")).toBeNull();
    expect(view.container.querySelector(".dash-sidebar")?.textContent).not.toContain("MacBook Pro");
  });

  it("switches Bot and group chat via clicks and ⌘0 / ⌘1..⌘9 shortcuts", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", (args) => [
      { session_id: `sess_${String(args?.bot_id)}`, project_id: "proj_acme", title: "Hi", created_at_ms: 1, updated_at_ms: 1 },
    ]);
    // The pane loads a Bot's latest chat when it names none.
    sdk.transport.onInvoke("chat_history", (args) => ({
      session_id: args?.session_id ?? `sess_${String(args?.bot_id)}`,
      messages: [],
    }));
    const view = mountDashboard(sdk);
    const selected = (selector: string) => need(view.container, selector).getAttribute("data-selected");
    const chatSelected = (id: string) => selected(`[data-chat-session-id="${id}"]`);
    await waitFor(() => expect(chatSelected("sess_bot_main")).toBe("true"));

    view.click('[data-bot-id="bot_reviewer"]');
    await waitFor(() => expect(chatSelected("sess_bot_reviewer")).toBe("true"));
    expect(chatSelected("sess_bot_main")).toBe("false");

    // A click on a Project opens its group chat; its #workspace row is selected.
    view.click('[data-project-id="proj_acme"] [data-action="select-project"]');
    expect(need(view.container, '[data-project-id="proj_acme"]').getAttribute("data-active")).toBe("true");
    expect(selected('[data-project-group="proj_acme"] [data-action="open-channel"]')).toBe("true");
    expect(chatSelected("sess_bot_reviewer")).toBe("false");

    fireEvent.keyDown(window, { key: "1", ctrlKey: true });
    await waitFor(() => expect(chatSelected("sess_bot_main")).toBe("true"));
    expect(need(view.container, '[data-project-id="proj_acme"]').getAttribute("data-active")).toBe("false");

    fireEvent.keyDown(window, { key: "0", metaKey: true });
    expect(need(view.container, '[data-project-id="proj_acme"]').getAttribute("data-active")).toBe("true");

    // Out-of-range and unmodified keys do nothing.
    fireEvent.keyDown(window, { key: "9", metaKey: true });
    fireEvent.keyDown(window, { key: "2" });
    expect(need(view.container, '[data-project-id="proj_acme"]').getAttribute("data-active")).toBe("true");
  });

  it("shows the open chat's Project and its Tasks in the side panel, and lets the user hide it", async () => {
    const view = mountDashboard();
    const toggle = need<HTMLButtonElement>(view.container, '[data-action="toggle-side-panel"]');
    const panel = need(view.container, ".dash-side-panel");
    expect(toggle.textContent).toBe("Tasks · 1");
    expect(panel.getAttribute("data-collapsed")).toBe("false");
    expect(need(panel, ".bs-proj-details-name").textContent).toBe("Acme Billing");
    await waitFor(() =>
      expect(callsOf(view.sdk, "project_read_manifest")).toContainEqual({ project_id: "proj_acme" }),
    );

    fireEvent.click(toggle);
    expect(panel.getAttribute("data-collapsed")).toBe("true");
    expect(toggle.getAttribute("aria-label")).toBe("Show side panel");
    fireEvent.click(toggle);
    expect(panel.getAttribute("data-collapsed")).toBe("false");
  });

  it("lists a Bot's chats under it, opens the one clicked, and starts a new chat from its picker", async () => {
    const sdk = createTestSdk();
    let list = [
      { session_id: "sess_b", project_id: "proj_acme", title: "Second chat", created_at_ms: 2, updated_at_ms: 20 },
      { session_id: "sess_a", project_id: "proj_acme", title: "First chat", created_at_ms: 1, updated_at_ms: 10 },
    ];
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_main" ? list : []));
    sdk.transport.onInvoke("chat_history", (args) => ({
      session_id: args?.session_id ?? "sess_b",
      messages: [],
    }));
    sdk.transport.onInvoke("chat_command_run", () => {
      list = [{ session_id: "sess_c", project_id: "proj_acme", title: "New chat", created_at_ms: 3, updated_at_ms: 30 }, ...list];
      return { kind: "new_session", session_id: "sess_c", reused: false };
    });
    const view = mountDashboard(sdk);
    const row = (id: string) => view.container.querySelector(`[data-chat-session-id="${id}"]`);

    // The Bot's latest chat opens, and its row is selected.
    await waitFor(() => expect(row("sess_b")?.getAttribute("data-selected")).toBe("true"));
    expect(row("sess_a")?.getAttribute("data-selected")).toBe("false");

    view.click('[data-chat-session-id="sess_a"]');
    await waitFor(() => expect(row("sess_a")?.getAttribute("data-selected")).toBe("true"));
    await waitFor(() =>
      expect(callsOf(sdk, "chat_history").at(-1)).toMatchObject({ session_id: "sess_a", project_id: "proj_acme" }),
    );

    // The Bot row opens its most recent chat again.
    view.click('[data-bot-id="bot_main"]');
    await waitFor(() => expect(row("sess_b")?.getAttribute("data-selected")).toBe("true"));

    view.click('[data-new-chat="bot_main"]');
    fireEvent.click(need(document.body, '[role="dialog"] [data-picker-project="proj_acme"]'));
    await waitFor(() => expect(row("sess_c")?.getAttribute("data-selected")).toBe("true"));
    expect(callsOf(sdk, "chat_history").at(-1)).toMatchObject({ session_id: "sess_c" });
    expect(row("sess_a")).toBeTruthy();
  });

  it("opens a chat in another Project with that Project, and focus narrows the sidebar", async () => {
    const sdk = createTestSdk();
    act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_writer"
        ? [{ session_id: "sess_w", project_id: "proj_beta", title: "Launch plan", created_at_ms: 1, updated_at_ms: 1 }]
        : [],
    );
    sdk.transport.onInvoke("chat_history", (args) => ({ session_id: args?.session_id ?? null, messages: [] }));
    const view = mountDashboard(sdk);
    await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_w"]')).not.toBeNull());

    view.click('[data-chat-session-id="sess_w"]');
    await waitFor(() =>
      expect(callsOf(sdk, "chat_history").at(-1)).toMatchObject({ session_id: "sess_w", project_id: "proj_beta" }),
    );
    expect(need(view.container, ".dash-side-panel .bs-proj-details-name").textContent).toBe("Beta Launch");

    const bots = () =>
      Array.from(view.container.querySelectorAll(".dash-sidebar [data-bot-id]")).map((el) =>
        el.getAttribute("data-bot-id"),
      );
    expect(bots()).toEqual(["bot_main", "bot_reviewer", "bot_writer"]);
    view.click('[data-project-id="proj_beta"] [data-action="focus-project"]');
    expect(bots()).toEqual(["bot_writer"]);
    expect(
      need(view.container, '[data-project-id="proj_beta"] [data-action="focus-project"]').getAttribute("aria-pressed"),
    ).toBe("true");
    view.click('[data-project-id="proj_beta"] [data-action="focus-project"]');
    expect(bots()).toEqual(["bot_main", "bot_reviewer", "bot_writer"]);
  });

  it("picks the first Bot in its Project when the World arrives", async () => {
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
    await waitFor(() =>
      expect(callsOf(sdk, "chat_history").at(-1)).toMatchObject({ bot_id: "bot_main", project_id: "proj_acme" }),
    );
  });

  it("opens Project Files in main area and inserts file path into active chat from Quick Nav without leaving chat", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_files_mounts", () => ({
      project_id: "proj_acme",
      mounts: [
        {
          mount_id: "local_dir",
          kind: "local_dir",
          label: "Docs",
          detail: "/repo/docs",
          writable: false,
          remote: false,
          root_path: "/repo/docs",
        },
      ],
      notices: [],
      pending_config_trust: false,
    }));
    sdk.transport.onInvoke("project_files_recent", () => [
      {
        project_id: "proj_acme",
        mount_id: "local_dir",
        mount_kind: "local_dir",
        uri: "local://local_dir/spec.md",
        name: "spec.md",
        display_path: "spec.md",
        insert_path: "/repo/docs/spec.md",
        opened_at_ms: Date.now(),
      },
    ]);
    sdk.transport.onInvoke("project_files_list", () => ({
      project_id: "proj_acme",
      mount_id: "local_dir",
      subpath: "",
      items: [],
    }));
    sdk.transport.onInvoke("project_files_record_recent", () => undefined);
    sdk.transport.onInvoke("project_files_read", () => ({
      project_id: "proj_acme",
      mount_id: "local_dir",
      mount_kind: "local_dir",
      mount_label: "Docs",
      uri: "local://local_dir/spec.md",
      name: "spec.md",
      display_path: "spec.md",
      insert_path: "/repo/docs/spec.md",
      writable: false,
      mime_type: "text/markdown",
      content_kind: "markdown",
      content: "# Spec\nDetails here.\n",
      data_url: null,
      size_bytes: 20,
      total_lines: 2,
      truncated: false,
    }));

    const view = mountDashboard(sdk);
    const input = need<HTMLTextAreaElement>(view.container, '[data-field="chat-input"]');
    fireEvent.change(input, { target: { value: "Please review" } });

    // Open Quick Nav while staying in chat and insert the file path into the active composer.
    view.click('[data-quick-files-project="proj_acme"]');
    await waitFor(() =>
      expect(document.body.querySelector('[data-action="insert-file-path"]')).not.toBeNull(),
    );
    fireEvent.click(need(document.body, '[data-action="insert-file-path"]'));

    // Still in chat, path inserted with smart spacing.
    expect(view.container.querySelector('[data-field="chat-input"]')).not.toBeNull();
    expect(need<HTMLTextAreaElement>(view.container, '[data-field="chat-input"]').value).toBe(
      "Please review /repo/docs/spec.md",
    );

    // Clicking the Files row opens the in-app Files space in the main stage.
    view.click('[data-project-files="proj_acme"]');
    expect(
      need(view.container, '[data-project-files="proj_acme"]').getAttribute("data-selected"),
    ).toBe("true");
    await waitFor(() =>
      expect(view.container.querySelector('[data-testid="files-overview"]')).not.toBeNull(),
    );
  });
});
