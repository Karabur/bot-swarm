import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ProjectCreateDialog } from "../src/components/project-create/ProjectCreateDialog.js";
import { projectIdFromName } from "../src/utils/project-id.js";
import { createTestSdk, renderWithSdk, type TestSdk } from "./harness.js";

interface SavedManifest {
  project_id: string;
  name: string;
  context: unknown[];
  bots: string[];
}

function acceptSaves(sdk: TestSdk): void {
  sdk.transport.onInvoke("project_save_manifest", (args) => ({
    project_id: (args as { manifest: { project_id: string } }).manifest.project_id,
    project_toml_path: "/tmp/project.toml",
    pending_config_trust: false,
  }));
}

function savedManifests(sdk: TestSdk): SavedManifest[] {
  return sdk.transport.calls
    .filter((call) => call.cmd === "project_save_manifest")
    .map((call) => (call.args as { manifest: SavedManifest }).manifest);
}

function controls(container: HTMLElement) {
  const q = <T extends Element>(selector: string): T => container.querySelector<T>(selector)!;
  return {
    name: () => q<HTMLInputElement>('[data-field="new-project-name"]'),
    folder: () => q<HTMLInputElement>('[data-field="project-folder"]'),
    addFolder: () => q<HTMLButtonElement>('[data-action="add-folder"]'),
    create: () => q<HTMLButtonElement>('[data-action="create-project"]'),
    cancel: () => q<HTMLButtonElement>('[data-action="cancel-create-project"]'),
    botBoxes: () => [...container.querySelectorAll<HTMLInputElement>("input[data-bot-id]")],
    folders: () =>
      [...container.querySelectorAll("[data-folder]")].map((item) =>
        item.getAttribute("data-folder"),
      ),
  };
}

function type(input: HTMLInputElement, value: string): void {
  fireEvent.change(input, { target: { value } });
}

describe("projectIdFromName", () => {
  it("slugifies names and falls back to a timestamp when empty", () => {
    expect(projectIdFromName("  --Acme: Billing v2!  ")).toBe("proj_acme_billing_v2");
    expect(projectIdFromName("???")).toMatch(/^proj_\d+$/);
  });
});

describe("<ProjectCreateDialog>", () => {
  it("creates a Project with folders and chosen Bots, then resets and notifies parent", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onCreated = vi.fn();
    const onDone = vi.fn();
    const { container } = renderWithSdk(
      <ProjectCreateDialog onCreated={onCreated} onDone={onDone} />,
      sdk,
    );
    const ui = controls(container);

    // Rejects blank names.
    type(ui.name(), "   ");
    fireEvent.click(ui.create());
    expect(container.textContent).toContain("Give the Project a name.");
    expect(savedManifests(sdk)).toEqual([]);

    type(ui.name(), "Web Relaunch");
    type(ui.folder(), "~/code/site");
    fireEvent.click(ui.addFolder());
    // Also includes an uncommitted folder still in the input.
    type(ui.folder(), "~/code/shared");

    const boxes = ui.botBoxes();
    fireEvent.click(boxes[0]);
    const dropped = boxes[0].dataset.botId;
    fireEvent.click(ui.create());

    await waitFor(() => expect(onCreated).toHaveBeenCalledWith("proj_web_relaunch", null));
    const [manifest] = savedManifests(sdk);
    expect(manifest.name).toBe("Web Relaunch");
    expect(manifest.context).toEqual([
      { kind: "local_dir", path: "~/code/site" },
      { kind: "local_dir", path: "~/code/shared" },
    ]);
    expect(manifest.bots).not.toContain(dropped);
    expect(onCreated.mock.invocationCallOrder[0]).toBeLessThan(onDone.mock.invocationCallOrder[0]);
    await waitFor(() => expect(ui.name().value).toBe(""));
    expect(ui.folders()).toEqual([]);
  });

  it("adds unique folders on Enter, removes folders, and reports Cancel", () => {
    const sdk = createTestSdk();
    const onCancel = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onCancel={onCancel} />, sdk);
    const ui = controls(container);

    type(ui.folder(), " ~/a ");
    fireEvent.keyDown(ui.folder(), { key: "Enter" });
    expect(ui.folders()).toEqual(["~/a"]);
    expect(savedManifests(sdk)).toEqual([]);

    type(ui.folder(), "~/a");
    fireEvent.click(ui.addFolder());
    expect(ui.folders()).toEqual(["~/a"]);

    fireEvent.click(container.querySelector('[aria-label="Remove ~/a"]')!);
    expect(ui.folders()).toEqual([]);

    fireEvent.click(ui.cancel());
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("includes newly arriving Bots while preserving typed draft and user unticks", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onDone = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onDone={onDone} />, sdk);
    const ui = controls(container);
    const snapshot = sdk.store.getSnapshot();

    type(ui.name(), "Docs");
    act(() =>
      sdk.store.loadSnapshot({
        ...snapshot,
        bots: [...snapshot.bots, { ...snapshot.bots[0], id: "bot_new", name: "New" }],
      }),
    );
    expect(ui.name().value).toBe("Docs");
    expect(ui.botBoxes().map((box) => box.checked)).toEqual([true, true, true]);

    fireEvent.click(container.querySelector('[data-bot-id="bot_new"]')!);
    fireEvent.click(ui.create());
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect([...savedManifests(sdk)[0].bots].sort()).toEqual(["bot_main", "bot_reviewer"]);
  });

  it("disables Create while saving, tracks dirty state, and preserves input on error", async () => {
    const sdk = createTestSdk();
    let failSave: (err: Error) => void = () => {};
    sdk.transport.onInvoke(
      "project_save_manifest",
      () => new Promise((_resolve, reject) => (failSave = reject)),
    );
    const onCreated = vi.fn();
    const onDirtyChange = vi.fn();
    const { container } = renderWithSdk(
      <ProjectCreateDialog onCreated={onCreated} onDirtyChange={onDirtyChange} />,
      sdk,
    );
    const ui = controls(container);

    expect(onDirtyChange).not.toHaveBeenCalled();
    type(ui.name(), "Docs");
    expect(onDirtyChange.mock.calls).toEqual([[true]]);

    fireEvent.click(ui.create());
    await waitFor(() => expect(ui.create().disabled).toBe(true));
    expect(onDirtyChange.mock.calls).toEqual([[true], [false]]);

    await act(async () => failSave(new Error("disk is full")));
    expect(container.textContent).toContain("disk is full");
    expect(ui.create().disabled).toBe(false);
    expect(ui.name().value).toBe("Docs");
    expect(onDirtyChange.mock.calls).toEqual([[true], [false], [true]]);
    expect(onCreated).not.toHaveBeenCalled();
  });

  it("forwards pending_config_trust notice and host-returned project_id", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () => ({
      project_id: "proj_from_host",
      project_toml_path: "/tmp/project.toml",
      pending_config_trust: true,
      pending_reason: "A generated skin is open.",
    }));
    const onCreated = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onCreated={onCreated} />, sdk);

    type(controls(container).name(), "Docs");
    fireEvent.click(controls(container).create());

    await waitFor(() => expect(onCreated).toHaveBeenCalled());
    const [projectId, notice] = onCreated.mock.calls[0];
    expect(projectId).toBe("proj_from_host");
    expect(notice).toContain("A generated skin is open.");
  });
});
