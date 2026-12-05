import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { NodeProjectSwitcher } from "../src/components/switcher/NodeProjectSwitcher.js";
import { createTestSdk, renderWithSdk, type TestSdk } from "./harness.js";

const NAME_FIELD = '[data-field="new-project-name"]';
const TOGGLE = '[data-action="toggle-create"]';

/** Answers `project_save_manifest` the way Core does for a trusted save. */
function acceptSaves(sdk: TestSdk): void {
  sdk.transport.onInvoke("project_save_manifest", (args) => ({
    project_id: (args?.manifest as { project_id: string }).project_id,
    sha256: "abc",
    project_toml_path: "/tmp/project.toml",
    pending_config_trust: false,
  }));
}

function savedManifests(sdk: TestSdk): unknown[] {
  return sdk.transport.calls
    .filter((call) => call.cmd === "project_save_manifest")
    .map((call) => call.args?.manifest);
}

describe("<NodeProjectSwitcher>", () => {
  it("lists the nodes and the Projects of the local node", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<NodeProjectSwitcher />, sdk);

    const local = container.querySelector('[data-node-id="node_local"]');
    expect(local).toBeTruthy();
    expect(local?.getAttribute("data-active")).toBe("true");
    expect(local?.getAttribute("data-single")).toBe("false");
    expect(local?.textContent).toBe("MacBook Pro");
    expect(local?.querySelector(".bs-dot-online")).toBeTruthy();

    const remote = container.querySelector('[data-node-id="node_linux"]');
    expect(remote?.getAttribute("data-active")).toBe("false");
    expect(remote?.querySelector(".bs-dot-idle")).toBeTruthy();

    // With no selection from the parent, the first Project is the active one.
    const project = container.querySelector('[data-project-id="proj_acme"]');
    expect(project?.getAttribute("data-active")).toBe("true");
    expect(project?.textContent).toBe("AAcme Billing");
  });

  it("says Projects, not Workspace (review-3 U24)", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<NodeProjectSwitcher />, sdk);
    expect(container.textContent).toContain("Projects");
    expect(container.textContent).not.toContain("Workspace");
  });

  it("marks the Project and the node that the parent selected", () => {
    const sdk = createTestSdk();
    const snapshot = sdk.store.getSnapshot();
    act(() =>
      sdk.store.loadSnapshot({
        ...snapshot,
        projects: [
          ...snapshot.projects,
          { id: "proj_mobile", name: "mobile app", node_id: "node_local", pending_config_trust: true },
        ],
      }),
    );
    const view = renderWithSdk(<NodeProjectSwitcher selectedProjectId="proj_mobile" />, sdk);
    const { container } = view;

    expect(
      container.querySelector('[data-project-id="proj_acme"]')?.getAttribute("data-active"),
    ).toBe("false");
    const mobile = container.querySelector('[data-project-id="proj_mobile"]');
    expect(mobile?.getAttribute("data-active")).toBe("true");
    // The glyph is the first letter in upper case; an untrusted Project has a "review" badge.
    expect(mobile?.textContent).toBe("Mmobile appreview");

    // The remote node has no Projects.
    view.unmount();
    const remote = renderWithSdk(<NodeProjectSwitcher selectedNodeId="node_linux" />, sdk).container;
    expect(
      remote.querySelector('[data-node-id="node_linux"]')?.getAttribute("data-active"),
    ).toBe("true");
    expect(
      remote.querySelector('[data-node-id="node_local"]')?.getAttribute("data-active"),
    ).toBe("false");
    expect(remote.querySelector("[data-project-id]")).toBeNull();
    expect(remote.textContent).toContain("No Projects yet.");
  });

  it("reports Project and node clicks", () => {
    const sdk = createTestSdk();
    const onSelectProject = vi.fn();
    const onSelectNode = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onSelectProject={onSelectProject} onSelectNode={onSelectNode} />,
      sdk,
    );

    fireEvent.click(container.querySelector('[data-project-id="proj_acme"]')!);
    expect(onSelectProject).toHaveBeenCalledWith("proj_acme");

    fireEvent.click(container.querySelector('[data-node-id="node_linux"]')!);
    expect(onSelectNode).toHaveBeenCalledWith("node_linux");
    expect(onSelectProject).toHaveBeenCalledTimes(1);
  });

  it("asks the parent for a new Project when it gives onCreateProject", () => {
    const sdk = createTestSdk();
    const onCreateProject = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onCreateProject={onCreateProject} />,
      sdk,
    );
    const toggle = container.querySelector(TOGGLE)!;
    expect(toggle.getAttribute("aria-label")).toBe("New Project");
    expect(toggle.getAttribute("title")).toBe("New Project");

    fireEvent.click(toggle);
    expect(onCreateProject).toHaveBeenCalledTimes(1);
    // The parent shows its own popup: the one-line form stays closed.
    expect(container.querySelector(NAME_FIELD)).toBeNull();
    expect(toggle.getAttribute("aria-label")).toBe("New Project");
  });

  it("adds a Project with its own one-line form when there is no onCreateProject", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onSelectProject = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onSelectProject={onSelectProject} />,
      sdk,
    );
    const toggle = container.querySelector(TOGGLE)!;

    fireEvent.click(toggle);
    const input = container.querySelector<HTMLInputElement>(NAME_FIELD)!;
    expect(document.activeElement).toBe(input);
    expect(toggle.getAttribute("aria-label")).toBe("Cancel");

    // An empty name saves nothing.
    fireEvent.click(container.querySelector('[data-action="create-project"]')!);
    expect(savedManifests(sdk)).toEqual([]);

    fireEvent.change(input, { target: { value: "  Web Relaunch " } });
    fireEvent.click(container.querySelector('[data-action="create-project"]')!);

    await waitFor(() => expect(onSelectProject).toHaveBeenCalledWith("proj_web_relaunch"));
    expect(savedManifests(sdk)).toEqual([
      { project_id: "proj_web_relaunch", name: "Web Relaunch", context: [] },
    ]);
    expect(container.querySelector(NAME_FIELD)).toBeNull();
    expect(toggle.getAttribute("aria-label")).toBe("New Project");

    // The next time, the form starts empty.
    fireEvent.click(toggle);
    expect(container.querySelector<HTMLInputElement>(NAME_FIELD)?.value).toBe("");
  });

  it("adds the Project on Enter, and closes the form on Escape or a second click", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onSelectProject = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onSelectProject={onSelectProject} />,
      sdk,
    );
    const toggle = container.querySelector(TOGGLE)!;

    fireEvent.click(toggle);
    fireEvent.change(container.querySelector(NAME_FIELD)!, { target: { value: "Docs" } });
    fireEvent.keyDown(container.querySelector(NAME_FIELD)!, { key: "Escape" });
    expect(container.querySelector(NAME_FIELD)).toBeNull();
    expect(savedManifests(sdk)).toEqual([]);

    // The typed name is still there when the form opens again.
    fireEvent.click(toggle);
    expect(container.querySelector<HTMLInputElement>(NAME_FIELD)?.value).toBe("Docs");
    fireEvent.click(toggle);
    expect(container.querySelector(NAME_FIELD)).toBeNull();

    fireEvent.click(toggle);
    fireEvent.keyDown(container.querySelector(NAME_FIELD)!, { key: "Enter" });
    await waitFor(() => expect(onSelectProject).toHaveBeenCalledWith("proj_docs"));
  });

  it("shows the error of a failed save and keeps the form open", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () => {
      throw new Error("disk is full");
    });
    const onSelectProject = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onSelectProject={onSelectProject} />,
      sdk,
    );

    fireEvent.click(container.querySelector(TOGGLE)!);
    fireEvent.change(container.querySelector(NAME_FIELD)!, { target: { value: "Docs" } });
    fireEvent.click(container.querySelector('[data-action="create-project"]')!);

    await waitFor(() => expect(container.textContent).toContain("disk is full"));
    expect(container.querySelector<HTMLInputElement>(NAME_FIELD)?.value).toBe("Docs");
    expect(onSelectProject).not.toHaveBeenCalled();

    // The next try clears the error.
    acceptSaves(sdk);
    fireEvent.click(container.querySelector('[data-action="create-project"]')!);
    await waitFor(() => expect(onSelectProject).toHaveBeenCalledWith("proj_docs"));
    expect(container.textContent).not.toContain("disk is full");
  });

  it("renders again when the World changes", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<NodeProjectSwitcher />, sdk);
    const snapshot = sdk.store.getSnapshot();

    act(() => sdk.store.loadSnapshot({ ...snapshot, nodes: snapshot.nodes.slice(0, 1) }));
    expect(container.querySelectorAll("[data-node-id]").length).toBe(1);
    expect(
      container.querySelector('[data-node-id="node_local"]')?.getAttribute("data-single"),
    ).toBe("true");

    act(() => sdk.store.loadSnapshot({ ...snapshot, nodes: [], projects: [] }));
    expect(container.querySelector("[data-node-id]")).toBeNull();
    expect(container.textContent).toContain("No Projects yet.");
  });
});
