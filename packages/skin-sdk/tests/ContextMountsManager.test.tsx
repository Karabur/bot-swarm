import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ContextMountsManager } from "../src/components/context-mounts/ContextMountsManager.js";
import { EMPTY_MOUNT_DRAFT, mountFromDraft } from "../src/components/context-mounts/mounts.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";

const LINEAR_MOUNT = {
  kind: "linear",
  team: "ACME",
  project: null,
  credential: "{{BS_SECRET:t}}",
  cache_mirror: false,
};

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

const savedArgs = (sdk: TestSdk): SavedArgs =>
  callsOf(sdk, "project_save_manifest")[0] as unknown as SavedArgs;

const type = (root: ParentNode, field: string, value: string) =>
  fireEvent.change(need(root, `[data-mount-field="${field}"]`), { target: { value } });

const click = (root: ParentNode, action: string) =>
  fireEvent.click(need(root, `[data-action="${action}"]`));

describe("mountFromDraft", () => {
  it("validates required fields and builds each mount kind", () => {
    expect(mountFromDraft(EMPTY_MOUNT_DRAFT)).toEqual({ error: "Local directory path is required." });
    expect(mountFromDraft({ ...EMPTY_MOUNT_DRAFT, kind: "ssh_dir", fields: { host: "h" } })).toEqual({
      error: "SSH host, path, and credential are required.",
    });
    expect(
      mountFromDraft({
        kind: "google_drive",
        fields: { folder_id: "f1", credential: "{{BS_SECRET:gd}}" },
        mirror: true,
      }),
    ).toEqual({
      mount: {
        kind: "google_drive",
        folder_id: "f1",
        credential: "{{BS_SECRET:gd}}",
        cache_mirror: true,
      },
    });
    expect(
      mountFromDraft({
        kind: "linear",
        fields: { team: "ACME", project: "Billing", credential: "{{BS_SECRET:lin}}" },
        mirror: false,
      }),
    ).toEqual({
      mount: {
        kind: "linear",
        team: "ACME",
        project: "Billing",
        credential: "{{BS_SECRET:lin}}",
        cache_mirror: false,
      },
    });
  });
});

describe("<ContextMountsManager>", () => {
  it("merges mounts added before initial load completes and preserves repo_path on save", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_read_manifest", () => storedManifest());
    sdk.transport.onInvoke("project_save_manifest", () => saveResult());
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);

    // Add and click Save while initial load is still in flight.
    type(container, "path", "docs");
    click(container, "add-mount");
    click(container, "save-mounts");

    await waitFor(() => expect(callsOf(sdk, "project_save_manifest")).toHaveLength(1));
    const saved = savedArgs(sdk);
    expect(saved.repo_path).toBe("/Users/dev/acme");
    expect(saved.manifest.context.map((m) => m.kind)).toEqual(["linear", "local_dir"]);
    await waitFor(() => expect(container.textContent).toContain("Context mounts saved."));
  });

  it("refuses to save when stored mounts cannot be loaded, then retries and merges on next save", async () => {
    const sdk = createTestSdk();
    let reads = 0;
    sdk.transport.onInvoke("project_read_manifest", () => {
      reads += 1;
      if (reads <= 2) throw new Error("database locked");
      return storedManifest();
    });
    sdk.transport.onInvoke("project_save_manifest", () => saveResult());
    const { container } = renderWithSdk(<ContextMountsManager projectId="proj_acme" />, sdk);
    await waitFor(() => expect(container.querySelector('[data-testid="mounts-load-error"]')).toBeTruthy());

    // First save retries load, still fails, saves nothing.
    click(container, "save-mounts");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Existing mounts could not be loaded, so nothing was saved: database locked",
      );
    });
    expect(callsOf(sdk, "project_save_manifest")).toHaveLength(0);

    // Second save retries load, succeeds, and merges mounts added in between.
    type(container, "path", "docs");
    click(container, "add-mount");
    click(container, "save-mounts");
    await waitFor(() => expect(callsOf(sdk, "project_save_manifest")).toHaveLength(1));
    expect(savedArgs(sdk).manifest.context.map((m) => m.kind)).toEqual(["linear", "local_dir"]);
    expect(container.querySelector('[data-testid="mounts-load-error"]')).toBeNull();
  });

  it("validates, adds, removes mounts, reports save errors, and resets on projectId change", async () => {
    const sdk = createTestSdk();
    let fail = true;
    sdk.transport.onInvoke("project_read_manifest", (args) =>
      args?.project_id === "proj_acme" ? storedManifest() : null,
    );
    sdk.transport.onInvoke("project_save_manifest", () => {
      if (fail) throw new Error("disk full");
      return saveResult();
    });
    const onSaved = vi.fn();
    const view = renderWithSdk(<ContextMountsManager projectId="proj_acme" onSaved={onSaved} />, sdk);
    const { container } = view;
    await waitFor(() => expect(container.textContent).toContain("linear: ACME"));

    // Validation error from MountForm.
    click(container, "add-mount");
    expect(container.textContent).toContain("Local directory path is required.");

    // Remove existing mount, fail save, then succeed.
    fireEvent.click(need(container, '[data-remove-index="0"]'));
    click(container, "save-mounts");
    await waitFor(() => expect(container.textContent).toContain("disk full"));
    expect(onSaved).not.toHaveBeenCalled();

    fail = false;
    click(container, "save-mounts");
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
    expect(onSaved.mock.calls[0][0].context).toEqual([]);

    // Switching project resets state.
    view.rerender(<ContextMountsManager projectId="proj_other" onSaved={onSaved} />);
    await waitFor(() => expect(container.textContent).toContain("No context mounts configured."));
  });

  it("requires a projectId before saving", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<ContextMountsManager />, sdk);
    click(container, "save-mounts");
    expect(container.textContent).toContain("Select a project before saving context mounts.");
    expect(sdk.transport.calls).toHaveLength(0);
  });
});
