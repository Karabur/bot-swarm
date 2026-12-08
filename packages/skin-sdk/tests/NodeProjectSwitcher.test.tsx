import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { NodeProjectSwitcher } from "../src/components/switcher/NodeProjectSwitcher.js";
import { createTestSdk, renderWithSdk, type TestSdk } from "./harness.js";

const NAME_FIELD = '[data-field="new-project-name"]';
const TOGGLE = '[data-action="toggle-create"]';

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
  it("lists nodes and Projects, reflects selection, and reports clicks", () => {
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

    const onSelectProject = vi.fn();
    const onSelectNode = vi.fn();
    const view = renderWithSdk(
      <NodeProjectSwitcher
        selectedProjectId="proj_mobile"
        onSelectProject={onSelectProject}
        onSelectNode={onSelectNode}
      />,
      sdk,
    );
    const { container } = view;

    expect(container.querySelector('[data-node-id="node_local"]')?.getAttribute("data-active")).toBe("true");
    const mobile = container.querySelector('[data-project-id="proj_mobile"]');
    expect(mobile?.getAttribute("data-active")).toBe("true");
    expect(mobile?.textContent).toContain("review");

    fireEvent.click(container.querySelector('[data-project-id="proj_acme"]')!);
    expect(onSelectProject).toHaveBeenCalledWith("proj_acme");
    fireEvent.click(container.querySelector('[data-node-id="node_linux"]')!);
    expect(onSelectNode).toHaveBeenCalledWith("node_linux");

    // Remote node has no Projects.
    view.rerender(<NodeProjectSwitcher selectedNodeId="node_linux" />);
    expect(container.querySelector("[data-project-id]")).toBeNull();
  });

  it("delegates Project creation to onCreateProject when provided", () => {
    const sdk = createTestSdk();
    const onCreateProject = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onCreateProject={onCreateProject} />,
      sdk,
    );
    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(onCreateProject).toHaveBeenCalledTimes(1);
    expect(container.querySelector(NAME_FIELD)).toBeNull();
  });

  it("creates a Project with its inline form (Add / Enter / Escape)", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onSelectProject = vi.fn();
    const { container } = renderWithSdk(
      <NodeProjectSwitcher onSelectProject={onSelectProject} />,
      sdk,
    );
    const toggle = container.querySelector(TOGGLE)!;

    fireEvent.click(toggle);
    // Blank name saves nothing.
    fireEvent.click(container.querySelector('[data-action="create-project"]')!);
    expect(savedManifests(sdk)).toEqual([]);

    // Escape closes without clearing the typed draft.
    fireEvent.change(container.querySelector(NAME_FIELD)!, { target: { value: "  Web Relaunch " } });
    fireEvent.keyDown(container.querySelector(NAME_FIELD)!, { key: "Escape" });
    expect(container.querySelector(NAME_FIELD)).toBeNull();

    // Reopening keeps draft; Enter submits and resets.
    fireEvent.click(toggle);
    expect(container.querySelector<HTMLInputElement>(NAME_FIELD)?.value).toBe("  Web Relaunch ");
    fireEvent.keyDown(container.querySelector(NAME_FIELD)!, { key: "Enter" });

    await waitFor(() => expect(onSelectProject).toHaveBeenCalledWith("proj_web_relaunch"));
    expect(savedManifests(sdk)).toEqual([
      { project_id: "proj_web_relaunch", name: "Web Relaunch", context: [] },
    ]);
    expect(container.querySelector(NAME_FIELD)).toBeNull();
  });

  it("shows a save error, keeps the form open, and clears it on retry", async () => {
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
    expect(onSelectProject).not.toHaveBeenCalled();

    acceptSaves(sdk);
    fireEvent.click(container.querySelector('[data-action="create-project"]')!);
    await waitFor(() => expect(onSelectProject).toHaveBeenCalledWith("proj_docs"));
    expect(container.textContent).not.toContain("disk is full");
  });
});
