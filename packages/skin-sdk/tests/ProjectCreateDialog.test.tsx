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

/** Answers `project_save_manifest` the way Core does for a trusted save. */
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

/** The form's controls, found by their `data-*` attributes. */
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
  it("makes proj_<slug> from the name", () => {
    expect(projectIdFromName("Web Relaunch")).toBe("proj_web_relaunch");
    expect(projectIdFromName("  --Acme: Billing v2!  ")).toBe("proj_acme_billing_v2");
  });

  it("uses the time when the name has no letter or digit", () => {
    expect(projectIdFromName("???")).toMatch(/^proj_\d+$/);
  });
});

describe("<ProjectCreateDialog>", () => {
  it("creates a Project with context folders and chosen Bots", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onCreated = vi.fn();
    const onDone = vi.fn();
    const { container } = renderWithSdk(
      <ProjectCreateDialog onCreated={onCreated} onDone={onDone} />,
      sdk,
    );
    const ui = controls(container);

    type(ui.name(), "Web Relaunch");
    type(ui.folder(), "~/code/site");
    fireEvent.click(ui.addFolder());
    const boxes = ui.botBoxes();
    expect(boxes.length).toBeGreaterThan(0);
    // All Bots start selected; untick the first one.
    expect(boxes.every((box) => box.checked)).toBe(true);
    fireEvent.click(boxes[0]);
    const dropped = boxes[0].dataset.botId;
    fireEvent.click(ui.create());

    await waitFor(() => expect(onCreated).toHaveBeenCalledWith("proj_web_relaunch", null));
    const [manifest] = savedManifests(sdk);
    expect(manifest.name).toBe("Web Relaunch");
    expect(manifest.context).toEqual([{ kind: "local_dir", path: "~/code/site" }]);
    expect(manifest.bots).not.toContain(dropped);
    expect(manifest.bots.length).toBe(boxes.length - 1);
    // The dialog tells its host to close it, after it reported the new Project.
    expect(onDone).toHaveBeenCalledTimes(1);
    expect(onCreated.mock.invocationCallOrder[0]).toBeLessThan(onDone.mock.invocationCallOrder[0]);
    // The form is empty again.
    await waitFor(() => expect(ui.name().value).toBe(""));
    expect(ui.folders()).toEqual([]);
  });

  it("labels its fields and shows each Bot with its role", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<ProjectCreateDialog />, sdk);
    const ui = controls(container);

    expect(ui.name().getAttribute("aria-label")).toBe("Project name");
    expect(ui.folder().getAttribute("aria-label")).toBe("Folder path");
    expect(ui.create().textContent).toBe("Create Project");
    expect(ui.cancel().textContent).toBe("Cancel");
    const main = container.querySelector('[data-bot-id="bot_main"]')?.closest("label");
    expect(main?.textContent).toBe("MainCoordinator");
  });

  it("asks for a name before it saves", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onCreated = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onCreated={onCreated} />, sdk);
    const ui = controls(container);

    type(ui.name(), "   ");
    fireEvent.click(ui.create());
    expect(container.textContent).toContain("Give the Project a name.");
    expect(savedManifests(sdk)).toEqual([]);

    // A good save removes the message.
    type(ui.name(), "Docs");
    fireEvent.click(ui.create());
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith("proj_docs", null));
    expect(container.textContent).not.toContain("Give the Project a name.");
  });

  it("adds a folder on Enter, ignores a repeated folder, and removes a folder", () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const { container } = renderWithSdk(<ProjectCreateDialog />, sdk);
    const ui = controls(container);

    type(ui.name(), "Docs");
    type(ui.folder(), " ~/a ");
    fireEvent.keyDown(ui.folder(), { key: "Enter" });
    expect(ui.folders()).toEqual(["~/a"]);
    expect(ui.folder().value).toBe("");
    // Enter in the folder input does not submit the form.
    expect(savedManifests(sdk)).toEqual([]);

    type(ui.folder(), "~/a");
    fireEvent.click(ui.addFolder());
    expect(ui.folders()).toEqual(["~/a"]);
    expect(ui.folder().value).toBe("~/a");

    type(ui.folder(), "~/b");
    fireEvent.click(ui.addFolder());
    expect(ui.folders()).toEqual(["~/a", "~/b"]);
    // The focus goes back to the input for the next folder.
    expect(document.activeElement).toBe(ui.folder());

    const remove = container.querySelector<HTMLButtonElement>('[aria-label="Remove ~/a"]')!;
    expect(remove.getAttribute("title")).toBe("Remove");
    fireEvent.click(remove);
    expect(ui.folders()).toEqual(["~/b"]);
  });

  it("counts a folder that is still in the input", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onDone = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onDone={onDone} />, sdk);
    const ui = controls(container);

    type(ui.name(), "Docs");
    type(ui.folder(), "~/a");
    fireEvent.click(ui.addFolder());
    type(ui.folder(), "~/b");
    fireEvent.click(ui.create());

    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(savedManifests(sdk)[0].context).toEqual([
      { kind: "local_dir", path: "~/a" },
      { kind: "local_dir", path: "~/b" },
    ]);
  });

  it("selects every Bot until the user picks, also a Bot that arrives later", async () => {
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
    // The World change keeps the typed name.
    expect(ui.name().value).toBe("Docs");
    expect(ui.botBoxes().map((box) => box.checked)).toEqual([true, true, true]);

    // Untick two Bots, then tick one of them again.
    fireEvent.click(container.querySelector('[data-bot-id="bot_main"]')!);
    fireEvent.click(container.querySelector('[data-bot-id="bot_new"]')!);
    fireEvent.click(container.querySelector('[data-bot-id="bot_main"]')!);
    fireEvent.click(ui.create());

    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect([...savedManifests(sdk)[0].bots].sort()).toEqual(["bot_main", "bot_reviewer"]);
  });

  it("says so when there are no Bots", () => {
    const sdk = createTestSdk();
    act(() => sdk.store.loadSnapshot({ ...sdk.store.getSnapshot(), bots: [] }));
    const { container } = renderWithSdk(<ProjectCreateDialog />, sdk);
    expect(controls(container).botBoxes()).toEqual([]);
    expect(container.textContent).toContain("No Bots yet. You can add them later.");
  });

  it("reports Cancel", () => {
    const sdk = createTestSdk();
    const onCancel = vi.fn();
    const onDone = vi.fn();
    const { container } = renderWithSdk(
      <ProjectCreateDialog onCancel={onCancel} onDone={onDone} />,
      sdk,
    );
    fireEvent.click(controls(container).cancel());
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onDone).not.toHaveBeenCalled();
    expect(sdk.transport.calls).toEqual([]);
  });

  it("reports when the form starts and stops holding input", async () => {
    const sdk = createTestSdk();
    acceptSaves(sdk);
    const onDirtyChange = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onDirtyChange={onDirtyChange} />, sdk);
    const ui = controls(container);
    // A new form is clean: no call.
    expect(onDirtyChange).not.toHaveBeenCalled();

    type(ui.name(), "D");
    expect(onDirtyChange.mock.calls).toEqual([[true]]);
    type(ui.name(), "Docs");
    expect(onDirtyChange).toHaveBeenCalledTimes(1);

    // Spaces are not a name; a folder in the input is not in the list yet.
    type(ui.name(), "  ");
    expect(onDirtyChange.mock.calls).toEqual([[true], [false]]);
    type(ui.folder(), "~/a");
    expect(onDirtyChange).toHaveBeenCalledTimes(2);

    fireEvent.click(ui.addFolder());
    expect(onDirtyChange.mock.calls).toEqual([[true], [false], [true]]);

    // A saved form holds nothing.
    type(ui.name(), "Docs");
    fireEvent.click(ui.create());
    await waitFor(() => expect(ui.name().value).toBe(""));
    expect(onDirtyChange.mock.calls).toEqual([[true], [false], [true], [false]]);
  });

  it("disables Create while it saves, and shows the error of a failed save", async () => {
    const sdk = createTestSdk();
    let failSave: (err: Error) => void = () => {};
    sdk.transport.onInvoke(
      "project_save_manifest",
      () => new Promise((_resolve, reject) => (failSave = reject)),
    );
    const onCreated = vi.fn();
    const onDone = vi.fn();
    const onDirtyChange = vi.fn();
    const { container } = renderWithSdk(
      <ProjectCreateDialog onCreated={onCreated} onDone={onDone} onDirtyChange={onDirtyChange} />,
      sdk,
    );
    const ui = controls(container);

    type(ui.name(), "Docs");
    fireEvent.click(ui.create());
    await waitFor(() => expect(ui.create().disabled).toBe(true));
    expect(ui.create().textContent).toBe("Creating…");
    // The input is on its way to Core: a close loses nothing.
    expect(onDirtyChange.mock.calls).toEqual([[true], [false]]);

    await act(async () => failSave(new Error("disk is full")));
    expect(container.textContent).toContain("disk is full");
    expect(ui.create().disabled).toBe(false);
    expect(ui.create().textContent).toBe("Create Project");
    // The input stays for another try.
    expect(ui.name().value).toBe("Docs");
    expect(onDirtyChange.mock.calls).toEqual([[true], [false], [true]]);
    expect(onCreated).not.toHaveBeenCalled();
    expect(onDone).not.toHaveBeenCalled();
  });

  it("passes the notice when the host waits for the user to trust the Project", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () => ({
      project_id: "proj_from_host",
      project_toml_path: "/tmp/project.toml",
      pending_config_trust: true,
      pending_reason: "A generated skin is open.",
    }));
    const onCreated = vi.fn();
    const { container } = renderWithSdk(<ProjectCreateDialog onCreated={onCreated} />, sdk);
    const ui = controls(container);

    type(ui.name(), "Docs");
    fireEvent.click(ui.create());

    await waitFor(() => expect(onCreated).toHaveBeenCalled());
    // The id comes from the host's answer.
    const [projectId, notice] = onCreated.mock.calls[0];
    expect(projectId).toBe("proj_from_host");
    expect(notice).toContain("A generated skin is open.");
  });
});
