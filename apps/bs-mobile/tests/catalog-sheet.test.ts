// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { mountMobileApp } from "../src/main.js";
import { MockMobileRpcTransport } from "../src/rpc.js";
import { MobileStore } from "../src/state.js";
import type { RemoteCatalogWithItems, WorldSnapshot } from "../src/types.js";

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function makeSnapshot(): WorldSnapshot {
  return {
    generated_at_ms: 1_764_470_000_000,
    nodes: [
      {
        id: "node_1",
        name: "Workstation",
        online: true,
        os: "macos",
        is_local: true,
        last_seen_ms: 1_764_470_000_000,
      },
    ],
    projects: [
      {
        id: "proj_acme",
        name: "Acme Core",
        node_id: "node_1",
        anchor_path: "/Users/dev/acme",
        pending_config_trust: false,
      },
    ],
    bots: [
      {
        id: "bot_builder",
        node_id: "node_1",
        project_id: "proj_acme",
        name: "Builder",
        role: "Engineer",
        state: "idle",
        activity: "idle",
        paused: false,
      },
      {
        id: "bot_qa",
        node_id: "node_1",
        project_id: "proj_acme",
        name: "QA",
        role: "Verifier",
        state: "idle",
        activity: "idle",
        paused: false,
      },
    ],
    sessions: [],
    subagents: [],
    recent_flows: [],
  };
}

describe("Catalog Action Sheet (T9.4, RES-3)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("dynamically reflects new YAML workflows and custom QuickJS plugin catalogs without rebuilding mobile", async () => {
    const initialWorkflows: RemoteCatalogWithItems = {
      descriptor: {
        catalog_id: "workflows",
        plugin_id: "bundled.workflows",
        title: "Workflows",
        icon: "workflow",
        launch_schema: [
          {
            name: "bot_id",
            label: "Assigned Bot",
            kind: "bot",
            required: true,
          },
        ],
      },
      items: [
        {
          id: "wf_pr_review",
          title: "PR Review",
          description: "Review open changes",
          inputs: [
            {
              name: "goal",
              label: "Review Focus",
              kind: "prompt",
              required: true,
            },
          ],
        },
      ],
    };

    const rpc = new MockMobileRpcTransport({
      snapshot: makeSnapshot(),
      catalogsByNode: { node_1: [initialWorkflows] },
      contextItemsByProject: {
        proj_acme: [
          "src/billing/tax.rs",
          "src/billing/invoice.rs",
          "docs/tax-spec.md",
        ],
      },
    });
    const listSpy = vi.spyOn(rpc, "listCatalogs");
    const searchSpy = vi.spyOn(rpc, "searchProjectContext");
    const launchSpy = vi.spyOn(rpc, "launchCatalogItem");

    const store = new MobileStore(rpc);
    await store.bootstrap();

    const root = document.createElement("div");
    document.body.appendChild(root);
    const unmount = mountMobileApp(root, store);

    // 1. Open catalog sheet via "+ Run..." button in Project Chat header
    root.querySelector<HTMLButtonElement>('[data-action="open-catalog"]')!.click();
    await flushMicrotasks();

    expect(listSpy).toHaveBeenCalledWith("node_1", "proj_acme");
    expect(
      root.querySelector('[data-action="select-catalog"][data-catalog-id="workflows"]'),
    ).not.toBeNull();
    expect(
      root.querySelector('[data-action="select-catalog-item"][data-item-id="wf_pr_review"]'),
    ).not.toBeNull();

    // Close modal, then dynamically add a new .yaml workflow AND a custom QuickJS plugin catalog on the remote node
    root
      .querySelector<HTMLButtonElement>('[data-modal="catalog"] [data-action="close-catalog"]')!
      .click();
    await flushMicrotasks();

    initialWorkflows.items.push({
      id: "wf_hotfix_yaml",
      title: "Hotfix Pipeline (YAML)",
      description: "Reproduce, patch, verify",
      inputs: [
        {
          name: "goal",
          label: "Hotfix Goal",
          kind: "prompt",
          required: true,
        },
        {
          name: "files",
          label: "Target Files",
          kind: "file_list",
          required: true,
        },
        {
          name: "severity",
          label: "Severity",
          kind: "select",
          options: ["p0", "p1", "p2"],
          default: "p1",
        },
        {
          name: "dry_run",
          label: "Dry Run",
          kind: "boolean",
          default: false,
        },
        {
          name: "max_iters",
          label: "Max Iterations",
          kind: "number",
          default: 3,
        },
      ],
    });

    rpc.catalogsByNode["node_1"].push({
      descriptor: {
        catalog_id: "quickjs_incidents",
        plugin_id: "user.quickjs.incidents",
        title: "QuickJS Incident Runbooks",
        launch_schema: [
          {
            name: "project_id",
            label: "Target Project",
            kind: "project",
            required: true,
          },
          {
            name: "bot_id",
            label: "Responder Bot",
            kind: "bot",
            required: true,
          },
        ],
      },
      items: [
        {
          id: "runbook_tax_rollback",
          title: "Tax Rollback Runbook",
          description: "QuickJS custom catalog item",
          inputs: [
            {
              name: "context",
              label: "Context Items",
              kind: "context_items",
              required: true,
            },
            {
              name: "reason",
              label: "Incident Reason",
              kind: "prompt",
              required: true,
            },
            {
              name: "ticket",
              label: "Ticket ID",
              kind: "text",
              required: true,
            },
            {
              name: "environment",
              label: "Environment",
              kind: "select",
              options: ["staging", "production"],
              default: "staging",
            },
            {
              name: "notify_channel",
              label: "Notify #group",
              kind: "boolean",
              default: true,
            },
            {
              name: "timeout_min",
              label: "Timeout (min)",
              kind: "number",
              default: 15,
            },
          ],
        },
      ],
    });

    // Re-open catalog sheet and verify both newly registered items appear immediately!
    root.querySelector<HTMLButtonElement>('[data-action="open-catalog"]')!.click();
    await flushMicrotasks();

    expect(
      root.querySelector(
        '[data-action="select-catalog-item"][data-item-id="wf_hotfix_yaml"]',
      ),
    ).not.toBeNull();
    const quickjsTab = root.querySelector<HTMLButtonElement>(
      '[data-action="select-catalog"][data-catalog-id="quickjs_incidents"]',
    )!;
    expect(quickjsTab).not.toBeNull();

    // Switch to the custom QuickJS plugin catalog
    quickjsTab.click();
    await flushMicrotasks();

    expect(
      root.querySelector(
        '[data-action="select-catalog-item"][data-item-id="runbook_tax_rollback"]',
      )?.textContent?.trim(),
    ).toBe("Tax Rollback Runbook");

    // Verify bot & project selects are populated from WorldSnapshot
    const botSelect = root.querySelector<HTMLSelectElement>(
      '[data-field-name="bot_id"][data-field-kind="bot"]',
    )!;
    expect(botSelect.options.length).toBe(2);
    botSelect.value = "bot_qa";
    botSelect.dispatchEvent(new Event("change"));

    const projSelect = root.querySelector<HTMLSelectElement>(
      '[data-field-name="project_id"][data-field-kind="project"]',
    )!;
    expect(projSelect.value).toBe("proj_acme");

    // Query searchProjectContext via context_items field and select returned chips
    const searchInput = root.querySelector<HTMLInputElement>(
      '[data-context-search="context"]',
    )!;
    searchInput.value = "tax";
    searchInput.dispatchEvent(new Event("input"));
    await flushMicrotasks();

    expect(searchSpy).toHaveBeenCalledWith("node_1", "proj_acme", "tax", 20);
    const chipTax = root.querySelector<HTMLButtonElement>(
      '[data-action="toggle-context-item"][data-field-name="context"][data-item-value="src/billing/tax.rs"]',
    )!;
    const chipSpec = root.querySelector<HTMLButtonElement>(
      '[data-action="toggle-context-item"][data-field-name="context"][data-item-value="docs/tax-spec.md"]',
    )!;
    expect(chipTax).not.toBeNull();
    expect(chipSpec).not.toBeNull();
    chipTax.click();
    chipSpec.click();

    // Fill prompt, text, select, boolean, and number fields
    const reasonEl = root.querySelector<HTMLTextAreaElement>(
      '[data-field-name="reason"][data-field-kind="prompt"]',
    )!;
    reasonEl.value = "Rollback tax rounding regression";
    reasonEl.dispatchEvent(new Event("input"));

    const ticketEl = root.querySelector<HTMLInputElement>(
      '[data-field-name="ticket"][data-field-kind="text"]',
    )!;
    ticketEl.value = "INC-402";
    ticketEl.dispatchEvent(new Event("input"));

    const envEl = root.querySelector<HTMLSelectElement>(
      '[data-field-name="environment"][data-field-kind="select"]',
    )!;
    envEl.value = "production";
    envEl.dispatchEvent(new Event("change"));

    const notifyEl = root.querySelector<HTMLInputElement>(
      '[data-field-name="notify_channel"][data-field-kind="boolean"]',
    )!;
    notifyEl.checked = false;
    notifyEl.dispatchEvent(new Event("change"));

    const timeoutEl = root.querySelector<HTMLInputElement>(
      '[data-field-name="timeout_min"][data-field-kind="number"]',
    )!;
    timeoutEl.value = "25";
    timeoutEl.dispatchEvent(new Event("input"));

    // Launch!
    root
      .querySelector<HTMLFormElement>('[data-form="launch-catalog-item"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(launchSpy).toHaveBeenCalledWith({
      nodeId: "node_1",
      catalogId: "quickjs_incidents",
      itemId: "runbook_tax_rollback",
      projectId: "proj_acme",
      botId: "bot_qa",
      params: {
        project_id: "proj_acme",
        bot_id: "bot_qa",
        context: ["src/billing/tax.rs", "docs/tax-spec.md"],
        reason: "Rollback tax rounding regression",
        ticket: "INC-402",
        environment: "production",
        notify_channel: false,
        timeout_min: 25,
      },
    });

    // Sheet closes and switches to Tasks tab showing newly spawned session and dag_steps
    expect(store.getState().activeModal).toBeNull();
    expect(store.getState().activeTab).toBe("tasks");
    expect(
      root.querySelector('[data-role="dag-steps"]')?.textContent,
    ).toContain("Run runbook_tax_rollback");

    unmount();
    await store.destroy();
  });
});
