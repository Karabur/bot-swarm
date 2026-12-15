// The Project list, its pickers and the Project details panel (`components/projects/`).
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { chatStartOptions } from "../src/components/projects/ChatStartPicker.js";
import { NoProjectDetails, ProjectDetails } from "../src/components/projects/ProjectDetails.js";
import { ProjectList } from "../src/components/projects/ProjectList.js";
import type { ProjectManifestView, ProjectSaveResult } from "../src/ipc.js";
import { callsOf, createTestSdk, hostResult, need, renderWithSdk, type TestSdk } from "./harness.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

const TOGGLE = '[data-action="toggle-create"]';
const NAME_FIELD = '[data-field="new-project-name"]';

function sdkWithTwoProjects(): TestSdk {
  const sdk = createTestSdk();
  act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
  return sdk;
}

function saved(): ProjectSaveResult {
  return { ...hostResult<ProjectSaveResult>("project_attach_bot"), pending_config_trust: false };
}

function acceptSaves(sdk: TestSdk): void {
  sdk.transport.onInvoke("project_save_manifest", () => saved());
}

describe("<ProjectList>", () => {
  it("lists the local node's Projects with their icons, and no node strip", async () => {
    const sdk = sdkWithTwoProjects();
    const view = renderWithSdk(<ProjectList selectedProjectId="proj_beta" />, sdk);
    const rows = Array.from(view.container.querySelectorAll(".bs-proj-item"));
    expect(rows.map((r) => r.getAttribute("data-project-id"))).toEqual(["proj_acme", "proj_beta"]);
    expect(view.container.querySelector(".bs-node-chip")).toBeNull();
    expect(view.container.textContent).not.toContain("Build Box");

    const glyph = (id: string) => need(view.container, `[data-project-id="${id}"] .bs-proj-glyph`);
    expect(glyph("proj_acme").textContent).toBe("A");
    await waitFor(() => expect(glyph("proj_beta").querySelector("svg")).not.toBeNull());
    expect(need(view.container, '[data-project-id="proj_beta"]').getAttribute("data-active")).toBe("true");
  });

  it("lists the group chat channel under each Project, selected while it is open", () => {
    const sdk = sdkWithTwoProjects();
    const onSelectProject = vi.fn();
    const view = renderWithSdk(
      <ProjectList selectedProjectId="proj_beta" onSelectProject={onSelectProject} />,
      sdk,
    );
    const channel = (id: string) =>
      need<HTMLButtonElement>(view.container, `[data-project-group="${id}"] [data-action="open-channel"]`);
    expect(channel("proj_acme").textContent).toBe("#workspace");
    expect(channel("proj_acme").getAttribute("data-channel-id")).toBe("proj:proj_acme:workspace");
    expect(channel("proj_acme").getAttribute("data-selected")).toBe("false");
    expect(channel("proj_beta").getAttribute("data-selected")).toBe("true");
    expect(channel("proj_beta").getAttribute("aria-current")).toBe("true");

    fireEvent.click(channel("proj_acme"));
    expect(onSelectProject).toHaveBeenCalledWith("proj_acme", "proj:proj_acme:workspace");
  });

  it("opens the group chat on a click and toggles focus with the focus button", () => {
    const sdk = sdkWithTwoProjects();
    const onSelectProject = vi.fn();
    const onFocusProject = vi.fn();
    const view = renderWithSdk(
      <ProjectList onSelectProject={onSelectProject} onFocusProject={onFocusProject} />,
      sdk,
    );
    fireEvent.click(need(view.container, '[data-project-id="proj_beta"] [data-action="select-project"]'));
    expect(onSelectProject).toHaveBeenCalledWith("proj_beta", "proj:proj_beta:workspace");

    const focus = (id: string) =>
      need<HTMLButtonElement>(view.container, `[data-project-id="${id}"] [data-action="focus-project"]`);
    expect(focus("proj_beta").getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(focus("proj_beta"));
    expect(onFocusProject).toHaveBeenLastCalledWith("proj_beta");
    expect(onSelectProject).toHaveBeenCalledTimes(1);

    view.rerender(
      <ProjectList
        focusedProjectId="proj_beta"
        onSelectProject={onSelectProject}
        onFocusProject={onFocusProject}
      />,
    );
    expect(focus("proj_beta").getAttribute("aria-pressed")).toBe("true");
    expect(need(view.container, '[data-project-id="proj_beta"]').getAttribute("data-focused")).toBe("true");
    fireEvent.click(focus("proj_beta"));
    expect(onFocusProject).toHaveBeenLastCalledWith(undefined);
  });

  it("starts a chat with a Bot of the Project from its picker", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("chat_command_run", () => ({ kind: "new_session", session_id: "sess_new" }));
    const onOpenChat = vi.fn();
    const view = renderWithSdk(<ProjectList onOpenChat={onOpenChat} />, sdk);
    fireEvent.click(view.getByRole("button", { name: "New chat in Beta Launch" }));
    const picker = view.getByRole("dialog", { name: "New chat with Beta Launch" });
    expect(document.activeElement).toBe(need(picker, '[data-field="chat-picker-search"]'));

    // Bots of the Project first; global Bots can join; Project-scoped Bots of others cannot.
    const rows = () => Array.from(picker.querySelectorAll(".bs-picker-row"));
    expect(rows().map((r) => [r.getAttribute("data-picker-bot"), r.getAttribute("data-member")])).toEqual([
      ["bot_writer", "true"],
    ]);
    expect(picker.querySelector(".bs-picker-heading")?.textContent).toBe("In Beta Launch");

    fireEvent.keyDown(need(picker, '[data-field="chat-picker-search"]'), { key: "Enter" });
    await waitFor(() => expect(onOpenChat).toHaveBeenCalledWith("bot_writer", "proj_beta", "sess_new"));
    expect(callsOf(sdk, "project_attach_bot")).toEqual([]);
    expect(view.queryByRole("dialog")).toBeNull();
  });

  it("picks, saves and clears a Project's icon", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("project_set_icon", () => saved());
    const view = renderWithSdk(<ProjectList />, sdk);
    fireEvent.click(view.getByRole("button", { name: "Change the icon of Acme Billing" }));
    const picker = view.getByRole("dialog", { name: "Icon of Acme Billing" });
    const search = need<HTMLInputElement>(picker, '[data-field="icon-search"]');
    expect(document.activeElement).toBe(search);
    // No icon yet: nothing to clear.
    expect(picker.querySelector('[data-action="clear-project-icon"]')).toBeNull();

    await waitFor(() => expect(picker.querySelector("[data-icon-name]")).not.toBeNull());
    fireEvent.change(search, { target: { value: "rocket" } });
    expect(picker.querySelector("[data-icon-name]")?.getAttribute("data-icon-name")).toBe("rocket");
    fireEvent.keyDown(search, { key: "Enter" });
    await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
    expect(callsOf(sdk, "project_set_icon")).toEqual([{ project_id: "proj_acme", icon: "rocket" }]);

    fireEvent.click(view.getByRole("button", { name: "Change the icon of Beta Launch" }));
    const second = view.getByRole("dialog", { name: "Icon of Beta Launch" });
    // The current icon comes first and is marked.
    await waitFor(() => expect(second.querySelector("[data-icon-name]")).not.toBeNull());
    const first = need(second, "[data-icon-name]");
    expect(first.getAttribute("data-icon-name")).toBe("rocket");
    expect(first.getAttribute("aria-selected")).toBe("true");
    fireEvent.click(need(second, '[data-action="clear-project-icon"]'));
    await waitFor(() =>
      expect(callsOf(sdk, "project_set_icon").at(-1)).toEqual({ project_id: "proj_beta", icon: null }),
    );
  });

  it("delegates Project creation to onCreateProject when provided", () => {
    const sdk = createTestSdk();
    const onCreateProject = vi.fn();
    const { container } = renderWithSdk(<ProjectList onCreateProject={onCreateProject} />, sdk);
    fireEvent.click(need(container, TOGGLE));
    expect(onCreateProject).toHaveBeenCalledTimes(1);
    expect(container.querySelector(NAME_FIELD)).toBeNull();
  });

  it("creates a Project with its inline form and opens its group chat", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onSelectProject = vi.fn();
    const { container } = renderWithSdk(<ProjectList onSelectProject={onSelectProject} />, sdk);
    fireEvent.click(need(container, TOGGLE));
    fireEvent.click(need(container, '[data-action="create-project"]'));
    expect(callsOf(sdk, "project_save_manifest")).toEqual([]);

    fireEvent.change(need(container, NAME_FIELD), { target: { value: "  Web Relaunch " } });
    fireEvent.keyDown(need(container, NAME_FIELD), { key: "Escape" });
    expect(container.querySelector(NAME_FIELD)).toBeNull();
    fireEvent.click(need(container, TOGGLE));
    expect(need<HTMLInputElement>(container, NAME_FIELD).value).toBe("  Web Relaunch ");
    fireEvent.keyDown(need(container, NAME_FIELD), { key: "Enter" });

    await waitFor(() =>
      expect(onSelectProject).toHaveBeenCalledWith("proj_web_relaunch", "proj:proj_web_relaunch:workspace"),
    );
    expect(callsOf(sdk, "project_save_manifest")).toEqual([
      { manifest: { project_id: "proj_web_relaunch", name: "Web Relaunch", context: [] } },
    ]);
  });

  it("shows a save error and keeps the form open", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () => {
      throw new Error("disk is full");
    });
    const { container } = renderWithSdk(<ProjectList />, sdk);
    fireEvent.click(need(container, TOGGLE));
    fireEvent.change(need(container, NAME_FIELD), { target: { value: "Docs" } });
    fireEvent.click(need(container, '[data-action="create-project"]'));
    await waitFor(() => expect(container.textContent).toContain("disk is full"));
    expect(container.querySelector(NAME_FIELD)).not.toBeNull();
  });
});

describe("<ChatStartPicker>", () => {
  it("orders members first and filters by the search", () => {
    const sdk = sdkWithTwoProjects();
    const bots = (projectId: string, query?: string) =>
      chatStartOptions(sdk.store, { projectId }, query).map((o) => [o.botId, o.member]);
    // proj_acme: its two scoped Bots, then the global Writer, which can join.
    expect(bots("proj_acme")).toEqual([
      ["bot_main", true],
      ["bot_reviewer", true],
      ["bot_writer", false],
    ]);
    expect(bots("proj_acme", "AUDIT")).toEqual([["bot_reviewer", true]]);

    const projects = (botId: string) =>
      chatStartOptions(sdk.store, { botId }).map((o) => [o.projectId, o.member]);
    // "No Project" first: every Bot can work without a Project.
    expect(projects("bot_writer")).toEqual([
      [null, true],
      ["proj_beta", true],
      ["proj_acme", false],
    ]);
    // A Project-scoped Bot joins no other Project.
    expect(projects("bot_main")).toEqual([
      [null, true],
      ["proj_acme", true],
    ]);
    const labels = (botId: string, query: string) =>
      chatStartOptions(sdk.store, { botId }, query).map((o) => o.label);
    expect(labels("bot_writer", "no proj")).toEqual(["No Project"]);
    expect(labels("bot_writer", "beta")).toEqual(["Beta Launch"]);
  });

  it("asks inline before it adds a Bot to a Project, then opens the new chat", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("project_attach_bot", () => saved());
    sdk.transport.onInvoke("chat_command_run", () => ({ kind: "new_session", session_id: "sess_new" }));
    const onOpenChat = vi.fn();
    const view = renderWithSdk(<ProjectList onOpenChat={onOpenChat} />, sdk);
    fireEvent.click(view.getByRole("button", { name: "New chat in Acme Billing" }));
    const picker = view.getByRole("dialog", { name: "New chat with Acme Billing" });
    expect(Array.from(picker.querySelectorAll(".bs-picker-heading")).map((h) => h.textContent)).toEqual([
      "In Acme Billing",
      "Other Bots",
    ]);

    fireEvent.click(need(picker, '[data-picker-bot="bot_writer"]'));
    const confirm = need(picker, ".bs-picker-confirm");
    expect(confirm.textContent).toContain("Add Writer to Acme Billing?");
    expect(callsOf(sdk, "project_attach_bot")).toEqual([]);

    fireEvent.click(need(picker, '[data-action="cancel-add-bot"]'));
    expect(picker.querySelector(".bs-picker-confirm")).toBeNull();

    fireEvent.click(need(picker, '[data-picker-bot="bot_writer"]'));
    expect(document.activeElement).toBe(need(picker, '[data-action="confirm-add-bot"]'));
    fireEvent.click(need(picker, '[data-action="confirm-add-bot"]'));
    await waitFor(() => expect(onOpenChat).toHaveBeenCalledWith("bot_writer", "proj_acme", "sess_new"));
    expect(callsOf(sdk, "project_attach_bot")).toEqual([{ project_id: "proj_acme", bot_id: "bot_writer" }]);
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_writer", project_id: "proj_acme", session_id: null },
    ]);
  });

  it("closes on Escape and moves the highlight with the arrow keys", () => {
    const sdk = sdkWithTwoProjects();
    const view = renderWithSdk(<ProjectList />, sdk);
    const button = view.getByRole("button", { name: "New chat in Acme Billing" });
    fireEvent.click(button);
    const picker = view.getByRole("dialog");
    const search = need(picker, '[data-field="chat-picker-search"]');
    const active = () => picker.querySelector('[data-active="true"]')?.getAttribute("data-picker-bot");
    expect(active()).toBe("bot_main");
    fireEvent.keyDown(search, { key: "ArrowDown" });
    fireEvent.keyDown(search, { key: "ArrowDown" });
    expect(active()).toBe("bot_writer");
    fireEvent.keyDown(search, { key: "ArrowDown" });
    expect(active()).toBe("bot_main");

    fireEvent.keyDown(search, { key: "Escape" });
    expect(view.queryByRole("dialog")).toBeNull();
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });
});

describe("<ProjectDetails>", () => {
  it("shows the Project's icon, name and context sources", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("project_read_manifest", (args) => ({
      ...hostResult<ProjectManifestView>("project_read_manifest"),
      project_id: String(args?.project_id),
      manifest: {
        project_id: String(args?.project_id),
        name: "Beta Launch",
        context: [
          { kind: "local_dir", path: "/Users/dev/beta", label: null },
          { kind: "ssh_dir", host: "build", user: "ci", path: "/srv", credential: "ssh-key" },
          { kind: "linear", team: "BETA", project: "Launch", credential: "linear" },
        ],
      },
    }));
    const onManageContext = vi.fn();
    const view = renderWithSdk(
      <ProjectDetails projectId="proj_beta" onManageContext={onManageContext} />,
      sdk,
    );
    expect(need(view.container, ".bs-proj-details-name").textContent).toBe("Beta Launch");
    await waitFor(() => expect(view.container.querySelectorAll(".bs-proj-context-item")).toHaveLength(3));
    const items = Array.from(view.container.querySelectorAll(".bs-proj-context-item")).map((li) => [
      li.querySelector(".bs-proj-context-kind")?.textContent,
      li.querySelector(".bs-proj-context-detail")?.textContent,
    ]);
    expect(items).toEqual([
      ["Local folder", "/Users/dev/beta"],
      ["SSH", "ci@build:/srv"],
      ["Linear", "BETA / Launch"],
    ]);
    await waitFor(() =>
      expect(need(view.container, ".bs-proj-details-head .bs-proj-glyph svg")).toBeTruthy(),
    );

    fireEvent.click(need(view.container, '[data-action="manage-project-context"]'));
    expect(onManageContext).toHaveBeenCalledWith("proj_beta");
  });

  it("says when a Project has no context, and shows nothing without a Project", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_read_manifest", () => ({
      ...hostResult<ProjectManifestView>("project_read_manifest"),
      manifest: { project_id: "proj_acme", name: "Acme Billing", context: [] },
    }));
    const view = renderWithSdk(<ProjectDetails projectId="proj_acme" />, sdk);
    await waitFor(() => expect(view.container.textContent).toContain("No context sources yet."));
    expect(view.container.querySelector('[data-action="manage-project-context"]')).toBeNull();

    view.rerender(<ProjectDetails projectId={null} />);
    expect(view.container.querySelector(".bs-proj-details")).toBeNull();
  });
});

describe("<NoProjectDetails>", () => {
  it("shows the default folder a chat without a Project runs in", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("default_workdir", () => "/Users/dev/.bot-swarm/workdir");
    const view = renderWithSdk(<NoProjectDetails />, sdk);
    expect(need(view.container, ".bs-proj-details-name").textContent).toBe("No Project");
    await waitFor(() =>
      expect(need(view.container, ".bs-proj-context-detail").textContent).toBe(
        "/Users/dev/.bot-swarm/workdir",
      ),
    );
    expect(need(view.container, ".bs-proj-context-kind").textContent).toBe("Default folder");
  });
});
