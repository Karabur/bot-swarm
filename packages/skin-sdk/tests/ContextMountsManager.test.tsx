import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  ContextMountsManager,
  type ContextMountsManagerProps,
} from "../src/components/context-mounts/ContextMountsManager.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";

const LINEAR_MOUNT = {
  kind: "linear",
  team: "ACME",
  project: null,
  credential: "{{BS_SECRET:t}}",
  cache_mirror: false,
};

/** The answer of `project_read_manifest` for a Project anchored in a repository. */
function storedManifest(projectId = "proj_acme"): Record<string, unknown> {
  return {
    project_id: projectId,
    repo_path: "/Users/dev/acme",
    manifest: { project_id: projectId, name: "Acme Billing", context: [LINEAR_MOUNT] },
    project_toml_path: "/Users/dev/acme/.bot-swarm/project.toml",
    pending_config_trust: false,
  };
}

function saveResult(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    project_id: "proj_acme",
    sha256: "abc",
    project_toml_path: "/tmp/project.toml",
    pending_config_trust: false,
    ...extra,
  };
}

interface SavedArgs {
  manifest: { project_id: string; name: string; context: Array<Record<string, unknown>> };
  repo_path: string | null;
}

function savedArgs(sdk: TestSdk): SavedArgs {
  return callsOf(sdk, "project_save_manifest")[0] as unknown as SavedArgs;
}

function type(root: ParentNode, field: string, value: string): void {
  fireEvent.change(need(root, `[data-mount-field="${field}"]`), { target: { value } });
}

function click(root: ParentNode, action: string): void {
  fireEvent.click(need(root, `[data-action="${action}"]`));
}

describe("<ContextMountsManager>", () => {
  it("adds a local_dir mount and saves the manifest", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () => saveResult());
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);

    // The save is asked for while the stored mounts still load.
    type(container, "path", "/Users/dev/acme");
    click(container, "add-mount");
    expect(container.textContent).toContain("local_dir: /Users/dev/acme");
    click(container, "save-mounts");

    await waitFor(() => {
      expect(callsOf(sdk, "project_save_manifest")).toHaveLength(1);
    });
    expect(savedArgs(sdk)).toEqual({
      manifest: {
        project_id: "proj_acme",
        name: "Acme Billing",
        context: [{ kind: "local_dir", path: "/Users/dev/acme", label: null }],
      },
      repo_path: null,
    });
    await waitFor(() => {
      expect(container.textContent).toContain("Context mounts saved.");
    });
  });

  it("starts from the stored mounts and keeps the repo path (review-3 U6)", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_read_manifest", () => storedManifest());
    sdk.transport.onInvoke("project_save_manifest", () => saveResult({ sha256: "x" }));
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    expect(container.textContent).toContain("Loading existing mounts…");

    await waitFor(() => {
      expect(container.querySelectorAll("[data-remove-index]")).toHaveLength(1);
    });
    expect(container.textContent).toContain("linear: ACME");
    expect(need(container, '[data-testid="project-repo-path"]').textContent).toContain(
      "/Users/dev/acme",
    );

    type(container, "path", "docs");
    click(container, "add-mount");
    click(container, "save-mounts");
    await waitFor(() => {
      expect(callsOf(sdk, "project_save_manifest")).toHaveLength(1);
    });
    const saved = savedArgs(sdk);
    expect(saved.repo_path).toBe("/Users/dev/acme");
    expect(saved.manifest.name).toBe("Acme Billing");
    expect(saved.manifest.context.map((m) => m.kind)).toEqual(["linear", "local_dir"]);
    await waitFor(() => {
      expect(container.textContent).toContain("Context mounts saved.");
    });
  });

  it("refuses to save when the stored mounts cannot be read", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_read_manifest", () => {
      throw new Error("database locked");
    });
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    await waitFor(() => {
      expect(container.querySelector('[data-testid="mounts-load-error"]')).toBeTruthy();
    });
    expect(need(container, '[data-testid="mounts-load-error"]').textContent).toBe(
      "Could not load existing mounts: database locked",
    );

    click(container, "save-mounts");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Existing mounts could not be loaded, so nothing was saved: database locked",
      );
    });
    // The save tried the load again before it gave up.
    expect(callsOf(sdk, "project_read_manifest")).toHaveLength(2);
    expect(callsOf(sdk, "project_save_manifest")).toHaveLength(0);
  });

  it("a save after a failed load reads again and keeps the mounts added in between", async () => {
    const sdk = createTestSdk();
    let reads = 0;
    sdk.transport.onInvoke("project_read_manifest", () => {
      reads += 1;
      if (reads === 1) throw new Error("database locked");
      return storedManifest();
    });
    sdk.transport.onInvoke("project_save_manifest", () => saveResult());
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    await waitFor(() => {
      expect(container.querySelector('[data-testid="mounts-load-error"]')).toBeTruthy();
    });

    type(container, "path", "docs");
    click(container, "add-mount");
    click(container, "save-mounts");
    await waitFor(() => {
      expect(callsOf(sdk, "project_save_manifest")).toHaveLength(1);
    });
    expect(savedArgs(sdk).manifest.context.map((m) => m.kind)).toEqual(["linear", "local_dir"]);
    expect(savedArgs(sdk).repo_path).toBe("/Users/dev/acme");
    await waitFor(() => {
      expect(container.textContent).toContain("Context mounts saved.");
    });
    expect(container.querySelector('[data-testid="mounts-load-error"]')).toBeNull();
  });

  it("calls onSaved with the manifest that Core took, and not after a failed save", async () => {
    const sdk = createTestSdk();
    let fail = true;
    sdk.transport.onInvoke("project_read_manifest", () => storedManifest());
    sdk.transport.onInvoke("project_save_manifest", () => {
      if (fail) throw new Error("disk full");
      return saveResult();
    });
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <ContextMountsManager projectId="proj_acme" onSaved={onSaved} />,
      sdk,
    );
    await waitFor(() => {
      expect(container.textContent).toContain("linear: ACME");
    });

    click(container, "save-mounts");
    await waitFor(() => {
      expect(container.textContent).toContain("disk full");
    });
    expect(onSaved).not.toHaveBeenCalled();

    fail = false;
    click(container, "save-mounts");
    await waitFor(() => {
      expect(onSaved).toHaveBeenCalledTimes(1);
    });
    expect(onSaved).toHaveBeenCalledWith({
      project_id: "proj_acme",
      name: "Acme Billing",
      context: [LINEAR_MOUNT],
    });
    expect(container.textContent).not.toContain("disk full");
  });

  it("tells the user when a save waits for Core approval", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () =>
      saveResult({ pending_config_trust: true, pending_reason: "A third-party skin ran." }),
    );
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    click(container, "save-mounts");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Confirm this change in the Bot Swarm approval window",
      );
    });
    expect(container.textContent).toContain("A third-party skin ran.");
  });

  it("makes a mount of each kind, names the missing values, and removes a mount", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_save_manifest", () => saveResult());
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    const pickKind = (kind: string): void => {
      fireEvent.change(need(container, '[data-field="mount-kind"]'), { target: { value: kind } });
    };

    click(container, "add-mount");
    expect(container.textContent).toContain("Local directory path is required.");

    pickKind("ssh_dir");
    type(container, "host", "staging.internal");
    click(container, "add-mount");
    expect(container.textContent).toContain("SSH host, path, and credential are required.");
    type(container, "path", "/srv/app");
    type(container, "user", "deploy");
    type(container, "credential", "{{BS_SECRET:ssh_key}}");
    click(container, "add-mount");
    expect(container.textContent).toContain("ssh_dir: deploy@staging.internal:/srv/app");
    expect(container.textContent).not.toContain("are required");
    // A new mount starts from empty inputs.
    expect(need<HTMLInputElement>(container, '[data-mount-field="host"]').value).toBe("");

    pickKind("google_drive");
    click(container, "add-mount");
    expect(container.textContent).toContain("Google Drive folder_id and credential are required.");
    type(container, "folder_id", "folder_1");
    type(container, "credential", "{{BS_SECRET:gdrive_oauth}}");
    fireEvent.click(need(container, '[data-field="mount-mirror"]'));
    click(container, "add-mount");
    expect(container.textContent).toContain("google_drive: folder_1 [mirrored]");

    pickKind("linear");
    click(container, "add-mount");
    expect(container.textContent).toContain("Linear team and credential are required.");
    type(container, "team", "ACME");
    type(container, "project", "Billing");
    type(container, "credential", "{{BS_SECRET:linear_token}}");
    click(container, "add-mount");
    expect(container.textContent).toContain("linear: ACME / Billing");

    fireEvent.click(need(container, '[data-remove-index="0"]'));
    expect(container.textContent).not.toContain("ssh_dir:");

    click(container, "save-mounts");
    await waitFor(() => {
      expect(callsOf(sdk, "project_save_manifest")).toHaveLength(1);
    });
    expect(savedArgs(sdk).manifest.context).toEqual([
      {
        kind: "google_drive",
        folder_id: "folder_1",
        credential: "{{BS_SECRET:gdrive_oauth}}",
        cache_mirror: true,
      },
      {
        kind: "linear",
        team: "ACME",
        project: "Billing",
        credential: "{{BS_SECRET:linear_token}}",
        cache_mirror: false,
      },
    ]);
    await waitFor(() => {
      expect(container.textContent).toContain("Context mounts saved.");
    });
  });

  it("shows the mounts of the new Project when projectId changes", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_read_manifest", (args) =>
      args?.project_id === "proj_acme" ? storedManifest() : null,
    );
    const view = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    await waitFor(() => {
      expect(view.container.textContent).toContain("linear: ACME");
    });

    view.rerender(<ContextMountsManager {...{ projectId: "proj_other" }} />);
    expect(view.container.textContent).not.toContain("linear: ACME");
    await waitFor(() => {
      expect(view.container.textContent).toContain("No context mounts configured.");
    });
    expect(view.container.querySelector('[data-testid="project-repo-path"]')).toBeNull();
  });

  it("asks for a Project before it saves", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<ContextMountsManager />, sdk);
    expect(container.textContent).toContain("No context mounts configured.");
    click(container, "save-mounts");
    expect(container.textContent).toContain("Select a project before saving context mounts.");
    expect(sdk.transport.calls).toHaveLength(0);
  });
});
