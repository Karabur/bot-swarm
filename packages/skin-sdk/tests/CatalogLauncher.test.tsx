import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CatalogLauncher, type CatalogLauncherProps } from "../src/components/catalog/CatalogLauncher.js";
import type { CatalogDescriptor, CatalogItem, CatalogListEntry } from "../src/types.js";
import { createTestSdk, renderWithSdk, type TestSdk } from "./harness.js";

const WORKFLOWS: CatalogDescriptor = {
  catalog_id: "workflows",
  plugin_id: "plugin-workflows",
  title: "Workflows",
  launch_schema: [
    { name: "project", label: "Project", kind: "project", required: true },
    { name: "bot", label: "Bot", kind: "bot", required: true },
    {
      name: "isolate_worktree",
      label: "Isolate Worktree",
      kind: "boolean",
      required: false,
      default: true,
    },
  ],
};

const POST_MERGE_VERIFY: CatalogItem = {
  id: "post-merge-verify",
  title: "Post Merge Verify",
  description: "Runs verification DAG",
  inputs: [
    { name: "prompt", label: "Prompt", kind: "prompt", required: true },
    { name: "files", label: "Files", kind: "file_list", required: false },
    { name: "context", label: "Context Items", kind: "context_items", required: false },
    { name: "mode", label: "Mode", kind: "select", options: ["fast", "thorough"], required: true },
    { name: "tag", label: "Tag", kind: "text", required: false },
    { name: "retries", label: "Retries", kind: "number", required: false, default: 2 },
  ],
};

const CODE_REVIEW: CatalogItem = {
  id: "code-review",
  title: "Automated Branch Review",
  inputs: [{ name: "prompt", label: "Prompt", kind: "prompt", required: false }],
};

const RECIPES: CatalogListEntry = {
  catalog: { catalog_id: "recipes", plugin_id: "plugin-recipes", title: "Recipes", launch_schema: [] },
  items: [{ id: "changelog", title: "Write changelog", inputs: [] }],
};

const LAUNCHED = { session_id: "sess_wf_1", status: "queued", workflow_id: "code-review" };

async function renderLauncher(sdk: TestSdk, catalogs: unknown, props: CatalogLauncherProps = {}) {
  sdk.transport.onInvoke("catalog_list", () => catalogs);
  const view = renderWithSdk(<CatalogLauncher {...props} />, sdk);
  await waitFor(() => expect(view.container.textContent).not.toContain("Loading catalogs..."));
  const { container } = view;
  return {
    ...view,
    input: (name: string) =>
      container.querySelector<HTMLInputElement>(`[data-input="${name}"]`)!,
    click: (selector: string): void => {
      fireEvent.click(container.querySelector(selector)!);
    },
    launchCalls: () =>
      sdk.transport.calls.filter((c) => c.cmd === "catalog_launch").map((c) => c.args),
  };
}

const LAUNCH = '[data-action="launch-catalog-item"]';

describe("<CatalogLauncher>", () => {
  it("shows catalog load_errors alongside valid items (`descriptor` wire shape)", async () => {
    const sdk = createTestSdk();
    const { container } = await renderLauncher(sdk, [
      {
        descriptor: { ...WORKFLOWS, launch_schema: [] },
        items: [CODE_REVIEW],
        load_errors: [
          { file: "broken.yaml", reason: "missing field `name`" },
          { file: null, reason: "directory is not readable" },
        ],
      },
    ]);

    const box = container.querySelector('[data-catalog-errors="workflows"]')!;
    expect(box.textContent).toContain("2 workflow files could not be loaded");
    expect(box.textContent).toContain("broken.yaml: missing field `name`");
    expect(box.querySelector('[data-load-error-file=""]')?.textContent).toBe(
      "directory is not readable",
    );
    expect(container.querySelector('[data-item-id="code-review"]')).toBeTruthy();
  });

  it("validates required fields and serializes every LaunchParamField kind on launch", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => LAUNCHED);
    const onLaunched = vi.fn();
    const { container, input, click, launchCalls } = await renderLauncher(
      sdk,
      [{ catalog: WORKFLOWS, items: [POST_MERGE_VERIFY] }],
      { onLaunched },
    );

    // Blocks launch while required Prompt is empty.
    click(LAUNCH);
    expect(container.textContent).toContain('Required field "Prompt" cannot be empty.');
    expect(launchCalls()).toEqual([]);

    fireEvent.change(input("prompt"), { target: { value: "Verify PR #42" } });
    fireEvent.change(input("bot"), { target: { value: "bot_reviewer" } });
    fireEvent.click(input("isolate_worktree"));
    fireEvent.change(input("files"), { target: { value: "src/main.rs, tests/tax.rs" } });
    fireEvent.change(input("context"), { target: { value: " docs/a.md ,, mount:acme " } });
    fireEvent.change(input("mode"), { target: { value: "thorough" } });
    fireEvent.change(input("tag"), { target: { value: "nightly" } });
    fireEvent.change(input("retries"), { target: { value: "" } });
    click(LAUNCH);

    await waitFor(() => expect(onLaunched).toHaveBeenCalledWith(LAUNCHED));
    expect(launchCalls()[0]).toMatchObject({
      catalog_id: "workflows",
      item_id: "post-merge-verify",
      params: {
        project: "proj_acme",
        bot: "bot_reviewer",
        isolate_worktree: false,
        prompt: "Verify PR #42",
        files: ["src/main.rs", "tests/tax.rs"],
        context: ["docs/a.md", "mount:acme"],
        mode: "thorough",
        tag: "nightly",
        retries: undefined,
      },
    });
    expect(container.textContent).toContain("Launched (queued): sess_wf_1");
  });

  it("switches catalogs and items (honoring initialCatalogId) and resets form state", async () => {
    const catalogs = [{ catalog: WORKFLOWS, items: [POST_MERGE_VERIFY, CODE_REVIEW] }, RECIPES];
    const named = await renderLauncher(createTestSdk(), catalogs, { initialCatalogId: "recipes" });
    expect(named.container.querySelector('[data-catalog-id="recipes"]')?.getAttribute("data-active")).toBe("true");
    expect(named.container.querySelector('[data-item-id="changelog"]')).toBeTruthy();
    named.unmount();

    const { container, input, click } = await renderLauncher(createTestSdk(), catalogs);
    fireEvent.change(input("prompt"), { target: { value: "Typed for first item" } });
    click('[data-item-id="code-review"]');
    expect(input("prompt").value).toBe("");
    expect(container.querySelector('[data-field-name="mode"]')).toBeNull();

    click('[data-catalog-id="recipes"]');
    expect(container.querySelector('[data-item-id="changelog"]')?.getAttribute("data-active")).toBe("true");
    click('[data-catalog-id="workflows"]');
    expect(container.querySelector('[data-item-id="post-merge-verify"]')?.getAttribute("data-active")).toBe("true");
  });

  it("scopes Bot options to projectId when World snapshot arrives", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => LAUNCHED);
    const snapshot = sdk.store.getSnapshot();
    act(() => sdk.store.loadSnapshot({ ...snapshot, projects: [], bots: [] }));
    const { container, input, click, launchCalls } = await renderLauncher(
      sdk,
      [{ catalog: WORKFLOWS, items: [CODE_REVIEW] }],
      { projectId: "proj_acme" },
    );

    click(LAUNCH);
    expect(container.textContent).toContain('Required field "Project" cannot be empty.');

    act(() =>
      sdk.store.loadSnapshot({
        ...snapshot,
        bots: [...snapshot.bots, { ...snapshot.bots[0], id: "bot_other", project_id: "proj_other" }],
      }),
    );
    const options = Array.from(input("bot").querySelectorAll("option")).map((o) => o.value);
    expect(options).toEqual(["bot_main", "bot_reviewer"]);

    click(LAUNCH);
    await waitFor(() => expect(launchCalls()).toHaveLength(1));
    expect(launchCalls()[0]?.params).toMatchObject({ project: "proj_acme", bot: "bot_main" });
  });

  it("handles Refresh, load errors, and launch failures", async () => {
    const sdk = createTestSdk();
    const { container, click } = await renderLauncher(sdk, []);
    expect(container.textContent).toContain("No catalogs registered.");

    sdk.transport.onInvoke("catalog_list", () => [RECIPES]);
    click('[data-action="refresh-catalogs"]');
    await waitFor(() => expect(container.querySelector('[data-catalog-id="recipes"]')).toBeTruthy());

    sdk.transport.onInvoke("catalog_launch", () => {
      throw new Error("no free Bot");
    });
    click(LAUNCH);
    await waitFor(() => expect(container.textContent).toContain("no free Bot"));

    sdk.transport.onInvoke("catalog_list", () => {
      throw new Error("plugin host is down");
    });
    click('[data-action="refresh-catalogs"]');
    await waitFor(() => expect(container.textContent).toContain("plugin host is down"));
  });
});
