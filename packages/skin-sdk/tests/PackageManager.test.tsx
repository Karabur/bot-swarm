import { act, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PackageManager } from "../src/components/packages/PackageManager.js";
import type { PackageRollbackResult, PackageSummary, UpstreamPrStatus } from "../src/types.js";
import { callsOf, createTestSdk, hostResult, renderWithSdk, type TestSdk } from "./harness.js";

const LOCAL_SKIN: PackageSummary = {
  id: "skin-classic-dashboard",
  name: "Classic Dashboard",
  kind: "skin",
  version: "0.1.0",
  layer: "local",
  upgrade_status: {
    status: "graduation_ready",
    package_id: "skin-classic-dashboard",
    local_hash: "abc",
    bundled_hash: "abc",
  },
  has_snapshots: true,
};

const BUNDLED_PLUGIN: PackageSummary = {
  id: "plugin-workflows",
  kind: "plugin",
  version: "1.2.0",
  layer: "bundled",
  upgrade_status: { status: "up_to_date" },
  has_snapshots: false,
};

const PR_REQUEST = {
  request_id: "req_1",
  package_id: "skin-classic-dashboard",
  file_count: 3,
  redaction_count: 1,
};
const PR_WAITING: UpstreamPrStatus = { ...PR_REQUEST, state: "awaiting_approval" };
const PR_SUBMITTED: UpstreamPrStatus = {
  ...PR_REQUEST,
  state: "submitted",
  pr_number: 17,
  pr_url: "https://github.com/bot-swarm/packages/pull/17",
};

/** Renders the manager and waits for the first package list. */
async function renderManager(sdk: TestSdk, packages: PackageSummary[]) {
  sdk.transport.onInvoke("package_list_all", () => packages);
  const view = renderWithSdk(<PackageManager />, sdk);
  await waitFor(() => expect(view.container.textContent).not.toContain("Loading packages..."));
  const click = (action: string): void => {
    fireEvent.click(view.container.querySelector(`[data-action="${action}"]`)!);
  };
  return { ...view, click };
}

function pickZip(container: HTMLElement, name: string): void {
  fireEvent.change(container.querySelector('[data-field="zip-upload"]')!, {
    target: { files: [new File(["PK"], name, { type: "application/zip" })] },
  });
}

/** Lets the pending promises and the timers of the next `ms` milliseconds run. */
async function advance(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

describe("<PackageManager>", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("lists the packages with the actions that their layer allows", async () => {
    const sdk = createTestSdk();
    const { container } = await renderManager(sdk, [LOCAL_SKIN, BUNDLED_PLUGIN]);

    const local = container.querySelector('[data-package-id="skin-classic-dashboard"]')!;
    expect(local.textContent).toContain("Classic Dashboard");
    expect(local.textContent).toContain("v0.1.0");
    for (const action of ["activate-skin", "rollback-package", "open-pr-form"]) {
      expect(local.querySelector(`[data-action="${action}"]`)).toBeTruthy();
    }

    // A package with no name shows its id. A bundled plugin has no actions.
    const bundled = container.querySelector('[data-package-id="plugin-workflows"]')!;
    expect(bundled.textContent).toContain("plugin-workflows");
    expect(bundled.querySelector("[data-action]")).toBeNull();
    expect(bundled.querySelector('[data-testid="graduation-banner"]')).toBeNull();
  });

  it("reports queued approvals and validation failures for .zip imports", async () => {
    const sdk = createTestSdk();
    const { container } = await renderManager(sdk, []);

    sdk.transport.onInvoke("package_import_zip", () => ({
      outcome: "queued_for_approval",
      req_id: "chg_1",
      package_id: "acme.neon",
      permission_delta: {},
    }));
    pickZip(container, "neon.zip");
    await waitFor(() => {
      expect(container.textContent).toContain("Import of acme.neon is waiting for your approval");
    });
    expect(callsOf(sdk, "package_import_zip")).toEqual([
      { filename: "neon.zip", bytes_base64: "UEs=" },
    ]);
    // The list is loaded again after an import that Core accepted.
    await waitFor(() => expect(callsOf(sdk, "package_list_all")).toHaveLength(2));

    sdk.transport.onInvoke("package_import_zip", () => ({
      outcome: "validation_failed",
      errors: ["reserved namespace", "missing manifest"],
    }));
    pickZip(container, "fake.zip");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Import rejected: reserved namespace; missing manifest",
      );
    });
    expect(container.textContent).not.toContain("waiting for your approval");
    expect(callsOf(sdk, "package_list_all")).toHaveLength(2);
  });

  it("reports an installed .zip and opens the file dialog from the Import button", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_import_zip", () => ({
      outcome: "installed",
      package_id: "acme.neon",
      version: "2.0.0",
      kind: "skin",
    }));
    const { container, click } = await renderManager(sdk, []);

    const input = container.querySelector<HTMLInputElement>('[data-field="zip-upload"]')!;
    expect(input.accept).toBe(".zip");
    const opened = vi.spyOn(input, "click");
    click("import-zip");
    expect(opened).toHaveBeenCalledTimes(1);

    pickZip(container, "neon.zip");
    await waitFor(() => expect(container.textContent).toContain("Imported acme.neon (2.0.0)"));
  });

  it("graduates a local override that matches the bundled package", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_graduate_override", () => null);
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);

    expect(container.querySelector('[data-testid="graduation-banner"]')?.textContent).toContain(
      "Override Graduation Ready",
    );
    click("graduate-override");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Graduated skin-classic-dashboard back to bundled release.",
      );
    });
    expect(callsOf(sdk, "package_graduate_override")).toEqual([
      { package_id: "skin-classic-dashboard" },
    ]);
    await waitFor(() => expect(callsOf(sdk, "package_list_all")).toHaveLength(2));
  });

  it("queues an upstream PR and follows it until the user submits it", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_submit_upstream_pr", () => PR_WAITING);
    sdk.transport.onInvoke("package_upstream_pr_status", () => PR_SUBMITTED);
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);
    vi.useFakeTimers();

    click("open-pr-form");
    const field = (key: string) =>
      container.querySelector<HTMLInputElement>(`[data-pr-field="${key}"]`)!;
    expect(field("upstream_owner").value).toBe("bot-swarm");
    expect(field("upstream_repo").value).toBe("packages");
    expect(field("branch_name").value).toBe("contrib/skin-classic-dashboard");
    expect(field("title").value).toBe("Update Classic Dashboard");
    fireEvent.change(field("title"), { target: { value: "Neon borders" } });
    fireEvent.change(field("body"), { target: { value: "Makes the borders glow." } });

    click("submit-upstream-pr");
    await advance(0);
    // The skin sends the request under `input` and never a token.
    const [sent] = callsOf(sdk, "package_submit_upstream_pr");
    expect(sent).toEqual({
      input: {
        package_id: "skin-classic-dashboard",
        upstream_owner: "bot-swarm",
        upstream_repo: "packages",
        base_branch: "main",
        branch_name: "contrib/skin-classic-dashboard",
        title: "Neon borders",
        body: "Makes the borders glow.",
      },
    });
    expect(JSON.stringify(sent)).not.toContain("token");
    expect(container.textContent).toContain("waits for your approval");
    expect(container.textContent).toContain("3 files, 1 redactions");
    // The form closes when Core has the request.
    expect(container.querySelector('[data-action="submit-upstream-pr"]')).toBeNull();

    // After the user submits in the approval window, the skin shows the PR.
    await advance(3000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toEqual([{ request_id: "req_1" }]);
    expect(container.textContent).toContain(
      "Opened PR #17: https://github.com/bot-swarm/packages/pull/17",
    );

    // A PR that is decided is not followed further.
    await advance(10_000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(1);
  });

  it("asks for the PR state again while it waits, and reports a discarded or failed PR", async () => {
    const sdk = createTestSdk();
    let answer: UpstreamPrStatus = PR_WAITING;
    sdk.transport.onInvoke("package_submit_upstream_pr", () => PR_WAITING);
    sdk.transport.onInvoke("package_upstream_pr_status", () => answer);
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);
    vi.useFakeTimers();

    click("open-pr-form");
    click("submit-upstream-pr");
    await advance(0);
    await advance(3000);
    await advance(3000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(2);
    expect(container.textContent).toContain("waits for your approval");

    answer = { ...PR_REQUEST, state: "discarded" };
    await advance(3000);
    expect(container.textContent).toContain(
      "The pull request for skin-classic-dashboard was discarded.",
    );

    // A PR that Core could not send is an error.
    sdk.transport.onInvoke("package_submit_upstream_pr", () => ({
      ...PR_REQUEST,
      state: "failed",
      error: "no GitHub token",
    }));
    click("open-pr-form");
    click("submit-upstream-pr");
    await advance(0);
    expect(container.textContent).toContain(
      "The pull request was not submitted: no GitHub token",
    );
    await advance(10_000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(3);
  });

  it("stops following a PR that Core does not know any more", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_submit_upstream_pr", () => PR_WAITING);
    sdk.transport.onInvoke("package_upstream_pr_status", () => {
      throw new Error("unknown request");
    });
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);
    vi.useFakeTimers();

    click("open-pr-form");
    click("submit-upstream-pr");
    await advance(0);
    await advance(3000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(1);
    await advance(10_000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(1);
    expect(container.textContent).toContain("waits for your approval");
    expect(container.textContent).not.toContain("unknown request");
  });

  it("stops following a PR when it is removed from the page", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_submit_upstream_pr", () => PR_WAITING);
    sdk.transport.onInvoke("package_upstream_pr_status", () => PR_WAITING);
    const { click, unmount } = await renderManager(sdk, [LOCAL_SKIN]);
    vi.useFakeTimers();

    click("open-pr-form");
    click("submit-upstream-pr");
    await advance(0);
    expect(vi.getTimerCount()).toBe(1);

    unmount();
    expect(vi.getTimerCount()).toBe(0);
    await advance(10_000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toEqual([]);
  });

  it("keeps the PR form open when Core refuses the request, and closes it on Cancel", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_submit_upstream_pr", () => {
      throw new Error("third-party skins cannot manage packages");
    });
    const { container, click, getByRole } = await renderManager(sdk, [LOCAL_SKIN]);

    click("open-pr-form");
    fireEvent.change(container.querySelector('[data-pr-field="upstream_owner"]')!, {
      target: { value: "acme" },
    });
    click("submit-upstream-pr");
    await waitFor(() => {
      expect(container.textContent).toContain("third-party skins cannot manage packages");
    });
    expect(container.querySelector('[data-action="submit-upstream-pr"]')).toBeTruthy();

    fireEvent.click(getByRole("button", { name: "Cancel" }));
    expect(container.querySelector('[data-pr-field="upstream_owner"]')).toBeNull();

    // The owner that the user typed is there when the form opens again.
    click("open-pr-form");
    expect(
      container.querySelector<HTMLInputElement>('[data-pr-field="upstream_owner"]')?.value,
    ).toBe("acme");
  });

  it("rolls a local package back to its latest snapshot", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_rollback", (args) => ({
      package_id: args?.package_id,
      snapshot_id: "snap_7",
      restored_at_ms: 1,
    }));
    const { container, click } = await renderManager(sdk, [
      LOCAL_SKIN,
      { ...LOCAL_SKIN, id: "skin-new", has_snapshots: false },
    ]);

    // Rollback needs a snapshot.
    expect(
      container.querySelector('[data-package-id="skin-new"] [data-action="rollback-package"]'),
    ).toBeNull();

    click("rollback-package");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Rolled back skin-classic-dashboard to snapshot snap_7",
      );
    });
  });

  it("offers Rollback for a package of the real host and reports the snapshot", async () => {
    const sdk = createTestSdk();
    const rolled = hostResult<PackageRollbackResult>("package_rollback");
    sdk.transport.onInvoke("package_rollback", () => rolled);
    const { container, click } = await renderManager(sdk, hostResult("package_list_all"));

    click("rollback-package");
    await waitFor(() => expect(container.textContent).toContain(rolled.snapshot_id));
  });

  it("activates a skin and shows the error when Core refuses", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("skin_activate", () => {
      throw new Error("skin is not installed");
    });
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);

    click("activate-skin");
    expect(callsOf(sdk, "skin_activate")).toEqual([{ skin_id: "skin-classic-dashboard" }]);
    await waitFor(() => expect(container.textContent).toContain("skin is not installed"));
  });

  it("tells the user when an upstream update needs a merge", async () => {
    const sdk = createTestSdk();
    const { container } = await renderManager(sdk, [
      {
        ...LOCAL_SKIN,
        upgrade_status: {
          status: "merge_required",
          package_id: LOCAL_SKIN.id,
          local_hash: "abc",
          bundled_hash: "def",
        },
      },
    ]);
    expect(container.textContent).toContain("Upstream update available (3-way merge required).");
    expect(container.querySelector('[data-action="graduate-override"]')).toBeNull();
  });

  it("loads the list again on Refresh and shows the error of a failed load", async () => {
    const sdk = createTestSdk();
    const { container, click } = await renderManager(sdk, [BUNDLED_PLUGIN]);

    sdk.transport.onInvoke("package_list_all", () => [BUNDLED_PLUGIN, LOCAL_SKIN]);
    click("refresh-packages");
    await waitFor(() => expect(container.querySelectorAll("[data-package-id]")).toHaveLength(2));

    sdk.transport.onInvoke("package_list_all", () => {
      throw new Error("core is busy");
    });
    click("refresh-packages");
    await waitFor(() => expect(container.textContent).toContain("core is busy"));
  });
});
