// The mark of a Project, its icon picker, its details and its deletion (`components/projects/`).
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { TopicPage } from "../src/components/crew/TopicPage.js";
import { ProjectDeleteDialog } from "../src/components/projects/ProjectDeleteDialog.js";
import { NoProjectDetails, ProjectDetails } from "../src/components/projects/ProjectDetails.js";
import type { ProjectDeleteResult, ProjectManifestView, ProjectSaveResult } from "../src/ipc.js";
import { ProjectMark, projectLetters } from "../src/ui/ProjectIcon.js";
import { callsOf, createTestSdk, hostResult, need, renderWithSdk, type TestSdk } from "./harness.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

function sdkWithTwoProjects(): TestSdk {
  const sdk = createTestSdk();
  act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
  return sdk;
}

function saved(): ProjectSaveResult {
  return { ...hostResult<ProjectSaveResult>("project_attach_bot"), pending_config_trust: false };
}

describe("the mark of a Project", () => {
  it("is its icon, else two letters of its name, and a circle for General", async () => {
    expect(projectLetters("Acme Billing")).toBe("AB");
    expect(projectLetters("Website")).toBe("WE");
    expect(projectLetters("the big-one, really")).toBe("TB");
    expect(projectLetters("7")).toBe("7");
    expect(projectLetters("…")).toBe("P");

    const view = renderWithSdk(
      <>
        <ProjectMark projectId="proj_acme" />
        <ProjectMark projectId="proj_beta" />
        <ProjectMark projectId={null} />
      </>,
      sdkWithTwoProjects(),
    );
    const marks = () => Array.from(view.container.querySelectorAll(".bs-proj-glyph"));
    expect(marks()[0]?.textContent).toBe("AB");
    // Letters until the icon is there.
    expect(marks()[1]?.textContent).toBe("BL");
    await waitFor(() => expect(marks()[1]?.getAttribute("data-project-icon")).toBe("rocket"));
    expect(marks()[1]?.textContent).toBe("");
    expect(marks()[2]?.getAttribute("data-project-icon")).toBe("general");
  });

  it("changes on the page of the Project: pick an icon, or use the letters again", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("project_set_icon", () => saved());
    const page = (projectId: string) => (
      <TopicPage place={{ kind: "page", door: "project", projectId }} topics={[]} onOpen={() => {}} />
    );
    const view = renderWithSdk(page("proj_acme"), sdk);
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

    view.rerender(page("proj_beta"));
    fireEvent.click(view.getByRole("button", { name: "Change the icon of Beta Launch" }));
    const second = view.getByRole("dialog", { name: "Icon of Beta Launch" });
    // The current icon comes first and is marked.
    await waitFor(() => expect(second.querySelector("[data-icon-name]")).not.toBeNull());
    const first = need(second, "[data-icon-name]");
    expect(first.getAttribute("data-icon-name")).toBe("rocket");
    expect(first.getAttribute("aria-selected")).toBe("true");
    const clear = need(second, '[data-action="clear-project-icon"]');
    expect(clear.textContent).toBe("Use letters");
    fireEvent.click(clear);
    await waitFor(() =>
      expect(callsOf(sdk, "project_set_icon").at(-1)).toEqual({ project_id: "proj_beta", icon: null }),
    );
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
    expect(need(view.container, ".bs-proj-details-name").textContent).toBe("General");
    await waitFor(() =>
      expect(need(view.container, ".bs-proj-context-detail").textContent).toBe(
        "/Users/dev/.bot-swarm/workdir",
      ),
    );
    expect(need(view.container, ".bs-proj-context-kind").textContent).toBe("Default folder");
  });
});

describe("<ProjectDeleteDialog>", () => {
  it("opens from the details of the Project", () => {
    const sdk = sdkWithTwoProjects();
    const onDeleteProject = vi.fn();
    sdk.transport.onInvoke("project_read_manifest", () => ({
      ...hostResult<ProjectManifestView>("project_read_manifest"),
      manifest: { project_id: "proj_acme", name: "Acme Billing", context: [] },
    }));
    const view = renderWithSdk(
      <ProjectDetails projectId="proj_acme" onDeleteProject={onDeleteProject} />,
      sdk,
    );
    fireEvent.click(need(view.container, '[data-action="delete-project"]'));
    expect(onDeleteProject).toHaveBeenLastCalledWith("proj_acme");
  });

  it("shows active session warning, repo safety notice, and calls project_delete on confirm", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("project_read_manifest", () => ({
      ...hostResult<ProjectManifestView>("project_read_manifest"),
      project_id: "proj_acme",
      repo_path: "/Users/dev/acme",
      manifest: { project_id: "proj_acme", name: "Acme Billing", context: [] },
    }));
    const deleteResult: ProjectDeleteResult = {
      ...hostResult<ProjectDeleteResult>("project_delete"),
      project_id: "proj_acme",
      name: "Acme Billing",
      workspace_removed: false,
    };
    sdk.transport.onInvoke("project_delete", () => deleteResult);

    const onDeleted = vi.fn();
    const onDone = vi.fn();
    const onCancel = vi.fn();
    const view = renderWithSdk(
      <ProjectDeleteDialog
        projectId="proj_acme"
        onDeleted={onDeleted}
        onDone={onDone}
        onCancel={onCancel}
      />,
      sdk,
    );

    expect(need(view.container, '[data-testid="delete-active-warning"]').textContent).toContain(
      "active session",
    );
    await waitFor(() => expect(view.container.textContent).toContain("/Users/dev/acme"));

    fireEvent.click(need(view.container, '[data-action="cancel-delete-project"]'));
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(callsOf(sdk, "project_delete")).toEqual([]);

    fireEvent.click(need(view.container, '[data-action="confirm-delete-project"]'));
    await waitFor(() => expect(onDeleted).toHaveBeenCalledWith(deleteResult));
    expect(onDone).toHaveBeenCalledTimes(1);
    expect(callsOf(sdk, "project_delete")).toEqual([{ project_id: "proj_acme" }]);
  });

  it("shows an error and stays open when project_delete fails", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("project_read_manifest", () => null);
    sdk.transport.onInvoke("project_delete", () => {
      throw new Error("permission denied");
    });
    const onDone = vi.fn();
    const view = renderWithSdk(<ProjectDeleteDialog projectId="proj_beta" onDone={onDone} />, sdk);
    fireEvent.click(need(view.container, '[data-action="confirm-delete-project"]'));
    await waitFor(() => expect(view.container.textContent).toContain("permission denied"));
    expect(onDone).not.toHaveBeenCalled();
  });
});
