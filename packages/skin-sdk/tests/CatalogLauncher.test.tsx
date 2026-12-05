import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { describeLoadErrors, normalizeCatalogEntries } from "../src/components/catalog/catalog-entries.js";
import { CatalogLauncher, type CatalogLauncherProps } from "../src/components/catalog/CatalogLauncher.js";
import type { CatalogLaunchResult } from "../src/ipc.js";
import type { CatalogDescriptor, CatalogItem, CatalogListEntry } from "../src/types.js";
import { createTestSdk, hostResult, renderWithSdk, type TestSdk } from "./harness.js";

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

/** Renders the launcher and waits for the catalogs. */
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
  it("shows workflow files that failed to load next to valid items (`descriptor` wire shape)", async () => {
    const sdk = createTestSdk();
    const { container } = await renderLauncher(sdk, [
      {
        descriptor: { ...WORKFLOWS, launch_schema: [] },
        items: [CODE_REVIEW],
        load_errors: [
          { file: "broken.yaml", reason: "missing field `name`" },
          { file: "<img src=x onerror=alert(1)>.yaml", reason: "unknown variant" },
          { file: null, reason: "directory is not readable" },
        ],
      },
    ]);

    const box = container.querySelector('[data-catalog-errors="workflows"]')!;
    expect(box.getAttribute("role")).toBe("alert");
    expect(box.textContent).toContain("3 workflow files could not be loaded");
    expect(box.textContent).toContain("broken.yaml: missing field `name`");
    expect(box.querySelector('[data-load-error-file="broken.yaml"]')).toBeTruthy();
    expect(box.querySelector('[data-load-error-file=""]')?.textContent).toBe(
      "directory is not readable",
    );
    // File names are rendered as text, never as HTML.
    expect(box.querySelector("img")).toBeNull();
    expect(box.textContent).toContain("<img src=x onerror=alert(1)>.yaml");
    // The valid workflow is still listed and selectable.
    expect(container.querySelector('[data-item-id="code-review"]')).toBeTruthy();
  });

  it("shows an input for each LaunchParamField kind and calls catalog_launch", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => LAUNCHED);
    const onLaunched = vi.fn();
    const { container, input, click, launchCalls } = await renderLauncher(
      sdk,
      [{ catalog: WORKFLOWS, items: [POST_MERGE_VERIFY] }],
      { onLaunched },
    );

    for (const kind of [
      "project",
      "bot",
      "boolean",
      "prompt",
      "file_list",
      "context_items",
      "select",
      "text",
      "number",
    ]) {
      expect(container.querySelector(`[data-field-kind="${kind}"]`)).toBeTruthy();
    }
    expect(container.querySelector('[data-field-name="prompt"] label')?.textContent).toBe("Prompt *");
    expect(container.querySelector('[data-item-id="post-merge-verify"]')?.textContent).toContain(
      "Runs verification DAG",
    );
    expect(container.querySelector(LAUNCH)?.textContent).toBe("Launch Post Merge Verify");

    fireEvent.change(input("prompt"), { target: { value: "Verify PR #42" } });
    fireEvent.change(input("files"), { target: { value: "src/main.rs, tests/tax.rs" } });
    click(LAUNCH);

    await waitFor(() => expect(onLaunched).toHaveBeenCalledWith(LAUNCHED));
    expect(launchCalls()).toHaveLength(1);
    expect(launchCalls()[0]).toMatchObject({
      catalog_id: "workflows",
      item_id: "post-merge-verify",
      params: {
        project: "proj_acme",
        bot: "bot_main",
        isolate_worktree: true,
        prompt: "Verify PR #42",
        files: ["src/main.rs", "tests/tax.rs"],
        context: [],
        mode: "fast",
        tag: "",
        retries: 2,
      },
    });
    expect(container.textContent).toContain("Launched (queued): sess_wf_1");
  });

  it("sends what the user enters in each kind of input", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => LAUNCHED);
    const { input, click, launchCalls } = await renderLauncher(sdk, [
      { catalog: WORKFLOWS, items: [POST_MERGE_VERIFY] },
    ]);

    fireEvent.change(input("prompt"), { target: { value: "Go" } });
    fireEvent.change(input("bot"), { target: { value: "bot_reviewer" } });
    fireEvent.click(input("isolate_worktree"));
    fireEvent.change(input("context"), { target: { value: " docs/a.md ,, mount:acme " } });
    fireEvent.change(input("mode"), { target: { value: "thorough" } });
    fireEvent.change(input("tag"), { target: { value: "nightly" } });
    fireEvent.change(input("retries"), { target: { value: "" } });
    click(LAUNCH);

    await waitFor(() => expect(launchCalls()).toHaveLength(1));
    expect(launchCalls()[0]?.params).toEqual({
      project: "proj_acme",
      bot: "bot_reviewer",
      isolate_worktree: false,
      prompt: "Go",
      files: [],
      context: ["docs/a.md", "mount:acme"],
      mode: "thorough",
      tag: "nightly",
      // An empty number input sends no number.
      retries: undefined,
    });
  });

  it("does not launch while a required field is empty", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => LAUNCHED);
    const onLaunched = vi.fn();
    const { container, input, click, launchCalls } = await renderLauncher(
      sdk,
      [{ catalog: WORKFLOWS, items: [POST_MERGE_VERIFY] }],
      { onLaunched },
    );

    click(LAUNCH);
    expect(container.textContent).toContain('Required field "Prompt" cannot be empty.');
    expect(launchCalls()).toEqual([]);

    fireEvent.change(input("prompt"), { target: { value: "Go" } });
    click(LAUNCH);
    await waitFor(() => expect(onLaunched).toHaveBeenCalledTimes(1));
    expect(container.textContent).not.toContain("cannot be empty");
  });

  it("shows the error of a failed launch and does not report a launch", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => {
      throw new Error("no free Bot");
    });
    const onLaunched = vi.fn();
    const { container, click } = await renderLauncher(sdk, [RECIPES], { onLaunched });

    click(LAUNCH);
    await waitFor(() => expect(container.textContent).toContain("no free Bot"));
    expect(onLaunched).not.toHaveBeenCalled();
    expect(container.querySelector(LAUNCH)?.textContent).toBe("Launch Write changelog");
  });

  it("opens the first catalog, or the one that `initialCatalogId` names", async () => {
    const catalogs = [{ catalog: WORKFLOWS, items: [CODE_REVIEW] }, RECIPES];
    const active = (container: HTMLElement, id: string) =>
      container.querySelector(`[data-catalog-id="${id}"]`)?.getAttribute("data-active");

    const first = await renderLauncher(createTestSdk(), catalogs);
    expect(active(first.container, "workflows")).toBe("true");
    expect(active(first.container, "recipes")).toBe("false");
    expect(first.container.querySelector('[data-item-id="code-review"]')).toBeTruthy();

    const named = await renderLauncher(createTestSdk(), catalogs, { initialCatalogId: "recipes" });
    expect(active(named.container, "recipes")).toBe("true");
    expect(active(named.container, "workflows")).toBe("false");
    expect(named.container.querySelector('[data-item-id="changelog"]')).toBeTruthy();
    expect(named.container.querySelector('[data-item-id="code-review"]')).toBeNull();
  });

  it("changes the catalog and the item on a click, and starts the form again", async () => {
    const sdk = createTestSdk();
    const { container, input, click } = await renderLauncher(sdk, [
      { catalog: WORKFLOWS, items: [POST_MERGE_VERIFY, CODE_REVIEW] },
      RECIPES,
    ]);
    const item = (id: string) => container.querySelector(`[data-item-id="${id}"]`);
    expect(item("post-merge-verify")?.getAttribute("data-active")).toBe("true");
    expect(item("code-review")?.getAttribute("data-active")).toBe("false");

    fireEvent.change(input("prompt"), { target: { value: "Typed for the first item" } });
    click('[data-item-id="code-review"]');
    expect(item("code-review")?.getAttribute("data-active")).toBe("true");
    expect(container.querySelector(LAUNCH)?.textContent).toBe("Launch Automated Branch Review");
    expect(input("prompt").value).toBe("");
    // The item's fields replace the fields of the item before it.
    expect(container.querySelector('[data-field-name="mode"]')).toBeNull();
    expect(container.querySelector('[data-field-name="project"]')).toBeTruthy();

    click('[data-catalog-id="recipes"]');
    expect(item("changelog")?.getAttribute("data-active")).toBe("true");
    expect(container.querySelector("[data-field-name]")).toBeNull();

    // A catalog opens with its first item.
    click('[data-catalog-id="workflows"]');
    expect(item("post-merge-verify")?.getAttribute("data-active")).toBe("true");
  });

  it("offers the Bots of `projectId` and follows the World", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_launch", () => LAUNCHED);
    const snapshot = sdk.store.getSnapshot();
    // The catalogs arrive before the World.
    act(() => sdk.store.loadSnapshot({ ...snapshot, projects: [], bots: [] }));
    const { container, input, click, launchCalls } = await renderLauncher(
      sdk,
      [{ catalog: WORKFLOWS, items: [CODE_REVIEW] }],
      { projectId: "proj_acme" },
    );
    expect(input("bot").querySelectorAll("option")).toHaveLength(0);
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
    expect(input("project").value).toBe("proj_acme");

    click(LAUNCH);
    await waitFor(() => expect(launchCalls()).toHaveLength(1));
    expect(launchCalls()[0]?.params).toMatchObject({ project: "proj_acme", bot: "bot_main" });
  });

  it("lists the catalogs of the real host and shows the launched session", async () => {
    const sdk = createTestSdk();
    const launched = hostResult<CatalogLaunchResult>("catalog_launch");
    sdk.transport.onInvoke("catalog_launch", () => launched);
    const { container, input, click } = await renderLauncher(sdk, hostResult("catalog_list"));

    expect(container.querySelector('[data-catalog-id="workflows"]')).toBeTruthy();
    expect(container.querySelector('[data-catalog-errors="workflows"]')).toBeTruthy();
    fireEvent.change(input("prompt"), { target: { value: "Review the branch" } });
    click(LAUNCH);
    await waitFor(() => expect(container.textContent).toContain(launched.session_id));
  });

  it("loads the catalogs again on Refresh", async () => {
    const sdk = createTestSdk();
    const { container, click } = await renderLauncher(sdk, []);
    expect(container.textContent).toContain("No catalogs registered.");

    sdk.transport.onInvoke("catalog_list", () => [RECIPES]);
    click('[data-action="refresh-catalogs"]');
    await waitFor(() => expect(container.querySelector('[data-catalog-id="recipes"]')).toBeTruthy());
    expect(container.textContent).not.toContain("No catalogs registered.");
  });

  it("shows the error of a failed load", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_list", () => {
      throw new Error("plugin host is down");
    });
    const { container } = renderWithSdk(<CatalogLauncher />, sdk);
    await waitFor(() => expect(container.textContent).toContain("plugin host is down"));
    expect(container.textContent).not.toContain("No catalogs registered.");
  });
});

describe("catalog entries", () => {
  it("normalizeCatalogEntries accepts both wire shapes and fills missing arrays", () => {
    const { launch_schema: _schema, ...bare } = WORKFLOWS;
    const { inputs: _inputs, ...bareItem } = CODE_REVIEW;
    expect(normalizeCatalogEntries(undefined)).toEqual([]);
    expect(
      normalizeCatalogEntries([
        { descriptor: bare, items: [bareItem] },
        { catalog: RECIPES.catalog },
        { items: [CODE_REVIEW] },
      ]),
    ).toEqual([
      {
        catalog: { ...bare, launch_schema: [] },
        items: [{ ...bareItem, inputs: [] }],
        load_errors: [],
      },
      { catalog: RECIPES.catalog, items: [], load_errors: [] },
    ]);
  });

  it("describeLoadErrors names workflow files, and the catalog for other sources", () => {
    const one = [{ file: "a.yaml", reason: "bad" }];
    const two = [...one, { file: "b.yaml", reason: "bad" }];
    const workflows = { catalog: WORKFLOWS, items: [] };
    expect(describeLoadErrors({ ...workflows, load_errors: one })).toBe(
      "1 workflow file could not be loaded",
    );
    expect(describeLoadErrors({ ...workflows, load_errors: two })).toBe(
      "2 workflow files could not be loaded",
    );
    expect(describeLoadErrors({ ...RECIPES, load_errors: one })).toBe(
      "1 source in Recipes could not be loaded",
    );
    expect(describeLoadErrors({ ...RECIPES, load_errors: two })).toBe(
      "2 sources in Recipes could not be loaded",
    );
  });
});
