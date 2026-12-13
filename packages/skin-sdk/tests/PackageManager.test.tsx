import { act, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PackageManager } from "../src/components/packages/PackageManager.js";
import type {
  PackageReview,
  PackageRollbackResult,
  PackageSummary,
  UpstreamPrStatus,
} from "../src/types.js";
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
  trusted: true,
};

const BUNDLED_PLUGIN: PackageSummary = {
  id: "plugin-workflows",
  kind: "plugin",
  version: "1.2.0",
  layer: "bundled",
  upgrade_status: { status: "up_to_date" },
  has_snapshots: false,
  trusted: true,
};

const PASSED: PackageReview = {
  verdict: "pass",
  summary: "No issues found.",
  findings: [],
  model: "claude-opus-5-5",
  reviewed_at_ms: 1,
};
const FAILED: PackageReview = {
  verdict: "fail",
  summary: "Sends the chat to an unknown host.",
  findings: [{ severity: "high", file: "index.html", issue: "posts messages to evil.example" }],
  model: "claude-opus-5-5",
  reviewed_at_ms: 2,
};

const INSTALLED_SKIN: PackageSummary = {
  id: "acme.neon",
  name: "Neon",
  kind: "skin",
  version: "1.0.0",
  layer: "installed",
  upgrade_status: { status: "up_to_date" },
  has_snapshots: false,
  trusted: false,
  review: FAILED,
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

async function advance(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

describe("<PackageManager>", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows actions appropriate to each package layer and upgrade status", async () => {
    const sdk = createTestSdk();
    const mergeNeeded: PackageSummary = {
      ...LOCAL_SKIN,
      id: "skin-merge",
      has_snapshots: false,
      upgrade_status: {
        status: "merge_required",
        package_id: "skin-merge",
        local_hash: "abc",
        bundled_hash: "def",
      },
    };
    const { container } = await renderManager(sdk, [LOCAL_SKIN, BUNDLED_PLUGIN, mergeNeeded]);

    const local = container.querySelector('[data-package-id="skin-classic-dashboard"]')!;
    expect(local.querySelector('[data-action="activate-skin"]')).toBeTruthy();
    expect(local.querySelector('[data-action="rollback-package"]')).toBeTruthy();
    expect(local.querySelector('[data-action="open-pr-form"]')).toBeTruthy();

    const bundled = container.querySelector('[data-package-id="plugin-workflows"]')!;
    expect(bundled.querySelector("[data-action]")).toBeNull();

    const merging = container.querySelector('[data-package-id="skin-merge"]')!;
    expect(merging.textContent).toContain("3-way merge required");
    expect(merging.querySelector('[data-action="rollback-package"]')).toBeNull();
    expect(merging.querySelector('[data-action="graduate-override"]')).toBeNull();
  });

  it("handles .zip imports: review failed, validation failure, and installed", async () => {
    const sdk = createTestSdk();
    const { container } = await renderManager(sdk, []);

    sdk.transport.onInvoke("package_import_zip", () => ({
      outcome: "review_failed",
      package_id: "acme.neon",
      review: FAILED,
    }));
    pickZip(container, "neon.zip");
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Not installed: the security review of acme.neon failed. Sends the chat to an unknown host. · high index.html: posts messages to evil.example",
      );
    });
    expect(callsOf(sdk, "package_import_zip")).toEqual([
      { filename: "neon.zip", bytes_base64: "UEs=" },
    ]);
    expect(callsOf(sdk, "package_list_all")).toHaveLength(1);

    sdk.transport.onInvoke("package_import_zip", () => ({
      outcome: "validation_failed",
      errors: ["reserved namespace", "missing manifest"],
    }));
    pickZip(container, "fake.zip");
    await waitFor(() => {
      expect(container.textContent).toContain("Import rejected: reserved namespace; missing manifest");
    });
    expect(callsOf(sdk, "package_list_all")).toHaveLength(1);

    sdk.transport.onInvoke("package_import_zip", () => ({
      outcome: "installed",
      package_id: "acme.neon",
      version: "2.0.0",
      kind: "skin",
      replaced: false,
      permission_delta: {},
      review: PASSED,
    }));
    pickZip(container, "neon.zip");
    await waitFor(() => {
      expect(container.textContent).toContain("Imported acme.neon (2.0.0): the security review passed.");
    });
    await waitFor(() => expect(callsOf(sdk, "package_list_all")).toHaveLength(2));
  });

  it("shows the review of an installed package and reviews it again", async () => {
    const sdk = createTestSdk();
    const { container, click } = await renderManager(sdk, [INSTALLED_SKIN]);

    const card = container.querySelector('[data-package-id="acme.neon"]')!;
    expect(card.querySelector('[data-testid="review-status"]')?.textContent).toBe("not reviewed");
    expect(card.querySelector('[data-testid="review-notice"]')?.textContent).toContain(
      "Security review failed: Sends the chat to an unknown host.",
    );
    expect(card.textContent).toContain("high · index.html: posts messages to evil.example");
    // A skin without a passing review cannot be activated.
    expect(card.querySelector('[data-action="activate-skin"]')).toBeNull();

    sdk.transport.onInvoke("package_review", () => FAILED);
    click("review-package");
    await waitFor(() => {
      expect(container.textContent).toContain("The security review of acme.neon failed.");
    });
    expect(callsOf(sdk, "package_review")).toEqual([{ package_id: "acme.neon" }]);

    sdk.transport.onInvoke("package_review", () => PASSED);
    sdk.transport.onInvoke("package_list_all", () => [
      { ...INSTALLED_SKIN, trusted: true, review: PASSED },
    ]);
    click("review-package");
    await waitFor(() => {
      expect(container.textContent).toContain("The security review of acme.neon passed.");
    });
    await waitFor(() => {
      expect(container.querySelector('[data-testid="review-status"]')?.textContent).toBe("reviewed");
    });
    expect(container.querySelector('[data-action="activate-skin"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="review-notice"]')).toBeNull();
  });

  it("graduates a local override and rolls back to a snapshot", async () => {
    const sdk = createTestSdk();
    const rolled = hostResult<PackageRollbackResult>("package_rollback");
    sdk.transport.onInvoke("package_graduate_override", () => null);
    sdk.transport.onInvoke("package_rollback", () => rolled);
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);

    click("graduate-override");
    await waitFor(() => {
      expect(container.textContent).toContain("Graduated skin-classic-dashboard back to bundled release.");
    });
    expect(callsOf(sdk, "package_graduate_override")).toEqual([{ package_id: "skin-classic-dashboard" }]);

    click("rollback-package");
    await waitFor(() => expect(container.textContent).toContain(rolled.snapshot_id));
  });

  it("queues an upstream PR, polls until decided, and stops on terminal state or poll error", async () => {
    const sdk = createTestSdk();
    let pollResponse: () => UpstreamPrStatus = () => PR_WAITING;
    sdk.transport.onInvoke("package_submit_upstream_pr", () => PR_WAITING);
    sdk.transport.onInvoke("package_upstream_pr_status", () => pollResponse());
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);
    vi.useFakeTimers();

    click("open-pr-form");
    const field = (key: string) => container.querySelector<HTMLInputElement>(`[data-pr-field="${key}"]`)!;
    fireEvent.change(field("title"), { target: { value: "Neon borders" } });
    fireEvent.change(field("body"), { target: { value: "Makes the borders glow." } });

    click("submit-upstream-pr");
    await advance(0);
    expect(callsOf(sdk, "package_submit_upstream_pr")[0]).toEqual({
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
    expect(container.textContent).toContain("waits for your approval");
    expect(container.querySelector('[data-action="submit-upstream-pr"]')).toBeNull();

    await advance(3000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(1);

    pollResponse = () => PR_SUBMITTED;
    await advance(3000);
    expect(container.textContent).toContain("Opened PR #17: https://github.com/bot-swarm/packages/pull/17");

    // Stops polling once decided.
    await advance(10_000);
    expect(callsOf(sdk, "package_upstream_pr_status")).toHaveLength(2);
  });

  it("keeps the PR form open with typed values when Core refuses the request", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("package_submit_upstream_pr", () => {
      throw new Error("this window cannot manage packages");
    });
    const { container, click, getByRole } = await renderManager(sdk, [LOCAL_SKIN]);

    click("open-pr-form");
    fireEvent.change(container.querySelector('[data-pr-field="upstream_owner"]')!, {
      target: { value: "acme" },
    });
    click("submit-upstream-pr");
    await waitFor(() => {
      expect(container.textContent).toContain("this window cannot manage packages");
    });
    expect(container.querySelector('[data-action="submit-upstream-pr"]')).toBeTruthy();

    fireEvent.click(getByRole("button", { name: "Cancel" }));
    expect(container.querySelector('[data-pr-field="upstream_owner"]')).toBeNull();
    click("open-pr-form");
    expect(container.querySelector<HTMLInputElement>('[data-pr-field="upstream_owner"]')?.value).toBe("acme");
  });

  it("activates a skin, refreshes the list, and displays IPC errors", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("skin_activate", () => {
      throw new Error("skin is not installed");
    });
    const { container, click } = await renderManager(sdk, [LOCAL_SKIN]);

    click("activate-skin");
    expect(callsOf(sdk, "skin_activate")).toEqual([{ skin_id: "skin-classic-dashboard" }]);
    await waitFor(() => expect(container.textContent).toContain("skin is not installed"));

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
