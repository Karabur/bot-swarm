// The Classic Dashboard skin (T7.1): `packages/bundled/skin-classic-dashboard`.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ClassicDashboard } from "../../bundled/skin-classic-dashboard/ClassicDashboard.js";
import { composerValue, typeComposer } from "./chat-fixture.js";
import { crewSdk } from "./crew-fixture.js";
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
    /** The title of the open topic, or `null` in another place. */
    topic: () => view.container.querySelector(".bs-chat-topbar h3")?.textContent ?? null,
    isSelected: (selector: string) =>
      need(view.container, selector).getAttribute("data-selected") === "true",
  };
}

describe("skin-classic-dashboard", () => {
  it("starts on the Overview, with the side panel closed and no node strip", () => {
    const view = mountDashboard();
    expect(view.container.querySelector('[data-testid="overview"]')).not.toBeNull();
    expect(view.isSelected('[data-action="open-overview"]')).toBe(true);
    const titlebar = need(view.container, ".dash-titlebar");
    expect(titlebar.getAttribute("data-tauri-drag-region")).toBe("deep");
    expect(titlebar.textContent).toContain("Bot Swarm");
    expect(titlebar.querySelector('[data-action="toggle-left-side"]')).not.toBeNull();
    expect(titlebar.querySelector('[data-action="toggle-side-panel"]')).not.toBeNull();
    const panel = need(view.container, ".dash-side-panel");
    expect(panel.getAttribute("data-collapsed")).toBe("true");
    expect(panel.hasAttribute("inert")).toBe(true);
    expect(view.container.querySelector(".dash-sidebar")?.textContent).not.toContain("MacBook Pro");
  });

  it("opens drawer panels and Core settings from the footer, a Bot page and the side panel", () => {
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

    view.click('[data-bot-id="bot_main"]');
    view.click('.dash-stage [data-about-bot="bot_main"]');
    expect(need(view.container, ".dash-side-head").textContent).toContain("About Main");
    view.click('.dash-side-panel [data-action="open-bot-details"]');
    expect(view.drawerKind()).toBe("bot_editor");

    view.click('[data-action="close-side-panel"]');
    view.click('[data-action="toggle-side-panel"]');
    view.click('.dash-side-panel [data-session-id="sess_task_1"]');
    expect(view.drawerKind()).toBe("session_inspector");

    view.click('[data-sidebar-view="project"]');
    view.click('[data-action="toggle-create"]');
    expect(view.drawerKind()).toBe("project_create");
  });

  it("opens a topic from the left side, and goes one step wider from its top", async () => {
    const view = mountDashboard(crewSdk());
    await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_post"]')).not.toBeNull());
    view.click('[data-chat-session-id="sess_post"]');
    expect(view.topic()).toBe("Draft the announcement");
    expect(view.isSelected('[data-chat-session-id="sess_post"]')).toBe(true);
    await waitFor(() =>
      expect(callsOf(view.sdk, "chat_history").at(-1)).toMatchObject({
        session_id: "sess_post",
        project_id: "proj_beta",
      }),
    );

    view.click('.dash-stage [data-action="open-project-page"]');
    expect(view.isSelected('[data-project-id="proj_beta"]')).toBe(true);
    view.click('.dash-stage [data-topic-section="current-chats"] summary');
    view.click('.dash-stage [data-topic="sess_post"]');
    // The same topic, now from the Project: only its row there is selected.
    expect(view.isSelected('[data-project-group="proj_beta"] [data-chat-session-id="sess_post"]')).toBe(true);
    view.click('[data-sidebar-view="bot"]');
    expect(view.isSelected('[data-bot-group="bot_writer"] [data-chat-session-id="sess_post"]')).toBe(false);
    view.click('[data-sidebar-view="project"]');
    view.click('.dash-stage [data-action="open-bot-page"]');
    expect(view.isSelected('[data-bot-id="bot_writer"]')).toBe(true);
  });

  it("starts a topic on the page of a Bot, opens it, and finishes it", async () => {
    const view = mountDashboard(crewSdk());
    await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_tax"]')).not.toBeNull());
    view.click('[data-bot-id="bot_main"]');
    const input = need<HTMLElement>(view.container, '[data-field="chat-input"]');
    typeComposer(input, "Check the invoices");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(view.isSelected('[data-chat-session-id="sess_new"]')).toBe(true));
    expect(callsOf(view.sdk, "chat_send_message")).toEqual([
      { bot_id: "bot_main", project_id: null, session_id: "sess_new", body: "Check the invoices" },
    ]);

    view.click('[data-action="finish-topic"]');
    await waitFor(() =>
      expect(view.container.querySelector('[data-chat-session-id="sess_new"]')).toBeNull(),
    );
    // The user stays in the topic; its Bot is selected now.
    expect(view.isSelected('[data-bot-id="bot_main"]')).toBe(true);
    await waitFor(() => expect(view.container.textContent).toContain("This topic is finished."));
  });

  it("asks a Bot in a Project directly from the Project sidebar without opening the Project page first", async () => {
    const view = mountDashboard(crewSdk());
    await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_tax"]')).not.toBeNull());
    view.click('[data-sidebar-view="project"]');
    view.click('[data-toggle-list="project:proj_acme"]');
    view.click('[data-project-group="proj_acme"] [data-project-bot="bot_reviewer"]');
    expect(view.isSelected('[data-project-group="proj_acme"] [data-project-bot="bot_reviewer"]')).toBe(true);
    const input = need<HTMLElement>(view.container, '[data-field="chat-input"]');
    expect(input.getAttribute("data-placeholder")).toBe(
      "Start a new topic with Reviewer about Acme Billing…",
    );
    typeComposer(input, "Audit the billing changes");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(view.isSelected('[data-project-group="proj_acme"] [data-chat-session-id="sess_new"]')).toBe(true),
    );
    expect(callsOf(view.sdk, "chat_send_message")).toEqual([
      { bot_id: "bot_reviewer", project_id: "proj_acme", session_id: "sess_new", body: "Audit the billing changes" },
    ]);
  });

  it("opens Bots with ⌘1..⌘9 and Everyone with ⌘0", () => {
    const view = mountDashboard();
    fireEvent.keyDown(window, { key: "2", ctrlKey: true });
    expect(view.isSelected('[data-bot-id="bot_reviewer"]')).toBe(true);
    fireEvent.keyDown(window, { key: "0", metaKey: true });
    expect(view.topic()).toBe("Everyone");
    expect(view.isSelected('[data-project-group="proj_acme"] [data-action="open-everyone"]')).toBe(true);
    // Out-of-range and unmodified keys do nothing.
    fireEvent.keyDown(window, { key: "9", metaKey: true });
    fireEvent.keyDown(window, { key: "2" });
    expect(view.topic()).toBe("Everyone");
  });

  it("shows the Project and the Tasks of the open place in the side panel", async () => {
    const view = mountDashboard();
    view.click('[data-sidebar-view="project"]');
    view.click('[data-project-id="proj_acme"]');
    const toggle = need(view.container, '[data-action="toggle-side-panel"]');
    const panel = need(view.container, ".dash-side-panel");
    expect(toggle.textContent).toBe("Tasks · 1");
    fireEvent.click(toggle);
    expect(panel.getAttribute("data-collapsed")).toBe("false");
    expect(panel.hasAttribute("inert")).toBe(false);
    expect(need(panel, ".bs-proj-details-name").textContent).toBe("Acme Billing");
    await waitFor(() =>
      expect(callsOf(view.sdk, "project_read_manifest")).toContainEqual({ project_id: "proj_acme" }),
    );
    fireEvent.click(toggle);
    expect(panel.getAttribute("data-collapsed")).toBe("true");
    // "About" on the page of the Project opens it too.
    view.click('[data-action="about-project"]');
    expect(panel.getAttribute("data-collapsed")).toBe("false");
  });

  it("opens the profile from the face in a topic, and keeps it while the user works on", async () => {
    const view = mountDashboard(crewSdk());
    await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_post"]')).not.toBeNull());
    view.click('[data-chat-session-id="sess_post"]');
    view.click('.dash-stage [data-action="about-bot"]');
    expect(view.container.querySelector('[data-profile="bot_writer"]')).not.toBeNull();
    view.click('[data-chat-session-id="sess_tax"]');
    expect(view.container.querySelector('[data-profile="bot_writer"]')).not.toBeNull();
  });

  it("closes and resizes the sides, and remembers it", () => {
    const sdk = createTestSdk();
    const view = mountDashboard(sdk);
    const left = () => need(view.container, ".dash-sidebar");
    const width = (name: string) =>
      need<HTMLElement>(view.container, ".dash-shell").style.getPropertyValue(`--dash-${name}`);
    const handle = need(view.container, ".dash-sidebar .bs-resize-handle");
    expect(width("left")).toBe("256px");
    fireEvent.pointerDown(handle, { button: 0, clientX: 256 });
    fireEvent.pointerMove(window, { clientX: 300 });
    expect(width("left")).toBe("300px");
    fireEvent.pointerMove(window, { clientX: 900 });
    fireEvent.pointerUp(window);
    fireEvent.pointerMove(window, { clientX: 210 });
    expect(width("left")).toBe("420px");
    fireEvent.keyDown(handle, { key: "ArrowLeft" });
    expect(width("left")).toBe("404px");
    // The right side gets wider to the left.
    fireEvent.keyDown(need(view.container, ".dash-side-panel .bs-resize-handle"), { key: "ArrowLeft" });
    expect(width("right")).toBe("336px");

    fireEvent.keyDown(window, { key: "b", code: "KeyB", metaKey: true });
    expect(left().hasAttribute("inert")).toBe(true);
    fireEvent.keyDown(window, { key: "∫", code: "KeyB", metaKey: true, altKey: true });
    expect(need(view.container, ".dash-side-panel").hasAttribute("inert")).toBe(false);

    view.unmount();
    const again = mountDashboard(sdk);
    expect(need(again.container, ".dash-sidebar").hasAttribute("inert")).toBe(true);
    // ⌘K opens the left side again and goes to the search.
    fireEvent.keyDown(window, { key: "k", code: "KeyK", metaKey: true });
    expect(need(again.container, ".dash-sidebar").hasAttribute("inert")).toBe(false);
    expect(document.activeElement).toBe(need(again.container, '[data-field="crew-search"]'));
    fireEvent.doubleClick(need(again.container, ".dash-sidebar .bs-resize-handle"));
    expect(need<HTMLElement>(again.container, ".dash-shell").style.getPropertyValue("--dash-left")).toBe("256px");
  });

  it("shows the crew when the World arrives", async () => {
    const sdk = createTestSdk();
    act(() =>
      sdk.store.loadSnapshot({ ...createSampleSnapshot(), projects: [], bots: [], sessions: [] }),
    );
    const view = mountDashboard(sdk);
    expect(view.container.textContent).toContain("Nobody here yet.");
    act(() => sdk.store.loadSnapshot(createSampleSnapshot()));
    await waitFor(() => expect(view.container.querySelector('[data-bot-id="bot_main"]')).not.toBeNull());
  });

  it("inserts a file path into the open topic from ⌘P, and opens Files from the page of a Project", async () => {
    const sdk = crewSdk();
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
    await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_tax"]')).not.toBeNull());
    view.click('[data-chat-session-id="sess_tax"]');
    const input = () => need<HTMLElement>(view.container, '[data-field="chat-input"]');
    typeComposer(input(), "Please review");

    fireEvent.keyDown(window, { key: "p", metaKey: true });
    await waitFor(() =>
      expect(document.body.querySelector('[data-action="insert-file-path"]')).not.toBeNull(),
    );
    fireEvent.click(need(document.body, '[data-action="insert-file-path"]'));
    // Still in the topic; the path has a space before it.
    expect(view.topic()).toBe("Fix the tax rounding");
    expect(composerValue(input())).toBe("Please review /repo/docs/spec.md");

    view.click('[data-sidebar-view="project"]');
    view.click('[data-project-id="proj_acme"]');
    view.click('[data-project-files="proj_acme"]');
    expect(view.isSelected('[data-project-id="proj_acme"]')).toBe(true);
    await waitFor(() =>
      expect(view.container.querySelector('[data-testid="files-overview"]')).not.toBeNull(),
    );

    // The draft of the topic is still there.
    view.click('[data-sidebar-view="bot"]');
    view.click('[data-bot-group="bot_main"] [data-chat-session-id="sess_tax"]');
    expect(composerValue(input())).toBe("Please review /repo/docs/spec.md");
  });

  it("deletes a Project from the side panel and goes to the Overview", async () => {
    const sdk = crewSdk();
    sdk.transport.onInvoke("project_read_manifest", () => null);
    sdk.transport.onInvoke("project_delete", (args) => {
      const id = String(args?.project_id);
      act(() => sdk.store.applyDelta({ type: "entity_removed", entity_kind: "project", id }));
      return {
        project_id: id,
        name: "Beta Launch",
        cancelled_sessions: 0,
        deleted_sessions: 0,
        workspace_removed: true,
      };
    });
    const view = mountDashboard(sdk);
    view.click('[data-sidebar-view="project"]');
    view.click('[data-project-id="proj_beta"]');
    view.click('[data-action="about-project"]');
    view.click('.dash-side-panel [data-action="delete-project"]');
    expect(view.drawerKind()).toBe("project_delete");
    fireEvent.click(need(view.container, '[data-action="cancel-delete-project"]'));
    expect(view.drawerKind()).toBeNull();

    view.click('.dash-side-panel [data-action="delete-project"]');
    fireEvent.click(need(view.container, '[data-action="confirm-delete-project"]'));
    await waitFor(() => expect(view.drawerKind()).toBeNull());
    expect(callsOf(sdk, "project_delete")).toEqual([{ project_id: "proj_beta" }]);
    expect(view.container.querySelector('[data-project-id="proj_beta"]')).toBeNull();
    expect(view.container.querySelector('[data-testid="overview"]')).not.toBeNull();
  });

  it("opens clicked project file paths in the right-side FilePreview and jumps to Files", async () => {
    const sdk = crewSdk();
    sdk.transport.onInvoke("chat_history", () => ({
      session_id: "sess_post",
      messages: [
        {
          msg_id: "ev_files",
          sender_kind: "bot",
          sender_id: "bot_dev",
          sender_name: "Developer",
          body: [
            "1. **Plain:** `docs/concept/demo1_plain_forest_key_v2.png`",
            "2. **Cliff:** `docs/concept/demo2_cliff_fortress_key_v2.png`",
          ].join("\n"),
          created_at_ms: 100,
        },
      ],
    }));
    sdk.transport.onInvoke("project_files_resolve", (args) => {
      const paths = (args?.paths as string[]) ?? [];
      return paths.map((query) => ({
        query,
        mount_id: "local_dir",
        uri: `local://local_dir/${query}`,
        name: query.split("/").at(-1) ?? query,
        display_path: query,
        insert_path: `/repo/${query}`,
        line: null,
      }));
    });
    sdk.transport.onInvoke("project_files_read", (args) => {
      const uri = String(args?.uri ?? "");
      const isSecond = uri.includes("demo2");
      return {
        project_id: "proj_beta",
        mount_id: "local_dir",
        mount_kind: "local_dir",
        mount_label: "repo",
        uri,
        name: isSecond ? "demo2_cliff_fortress_key_v2.png" : "demo1_plain_forest_key_v2.png",
        display_path: isSecond
          ? "docs/concept/demo2_cliff_fortress_key_v2.png"
          : "docs/concept/demo1_plain_forest_key_v2.png",
        insert_path: isSecond
          ? "/repo/docs/concept/demo2_cliff_fortress_key_v2.png"
          : "/repo/docs/concept/demo1_plain_forest_key_v2.png",
        writable: false,
        mime_type: "image/png",
        content_kind: "image",
        content: "",
        data_url: isSecond ? "data:image/png;base64,DDD2" : "data:image/png;base64,DDD1",
        size_bytes: 2048,
        total_lines: 0,
        truncated: false,
      };
    });
    sdk.transport.onInvoke("project_files_mounts", () => ({
      project_id: "proj_beta",
      mounts: [],
      notices: [],
      pending_config_trust: false,
    }));
    sdk.transport.onInvoke("project_files_recent", () => []);

    const view = mountDashboard(sdk);
    await waitFor(() =>
      expect(view.container.querySelector('[data-chat-session-id="sess_post"]')).not.toBeNull(),
    );
    view.click('[data-chat-session-id="sess_post"]');

    const firstFileBtn = await waitFor(() => {
      const btn = view.container.querySelector(
        'button[data-file-path="docs/concept/demo1_plain_forest_key_v2.png"]',
      );
      expect(btn).not.toBeNull();
      return btn!;
    });

    fireEvent.click(firstFileBtn);
    await waitFor(() => {
      const side = view.container.querySelector(".dash-side-panel");
      expect(side?.getAttribute("data-collapsed")).toBe("false");
      expect(side?.getAttribute("data-view")).toBe("file");
      expect(
        side?.querySelector('[data-testid="files-image-preview"] img')?.getAttribute("src"),
      ).toBe("data:image/png;base64,DDD1");
    });

    // Clicking the second file switches the right-side preview in place.
    fireEvent.click(
      need(view.container, 'button[data-file-path="docs/concept/demo2_cliff_fortress_key_v2.png"]'),
    );
    await waitFor(() =>
      expect(
        view.container
          .querySelector('.dash-side-panel [data-testid="files-image-preview"] img')
          ?.getAttribute("src"),
      ).toBe("data:image/png;base64,DDD2"),
    );

    // Clicking "Open in Files" navigates to ProjectFilesView with that file selected.
    fireEvent.click(need(view.container, '.dash-side-panel [data-action="open-in-files"]'));
    await waitFor(() =>
      expect(view.container.querySelector('.bs-files-view [data-testid="files-image-preview"]')).not.toBeNull(),
    );
  });
});
