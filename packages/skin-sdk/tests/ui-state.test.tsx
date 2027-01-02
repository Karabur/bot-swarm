// UI state persistence across restarts (Core IPC `ui_state_get` / `ui_state_set` + `localStorage`).
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ClassicDashboard } from "../../bundled/skin-classic-dashboard/ClassicDashboard.js";
import { IronHud } from "../../bundled/skin-iron-hud/IronHud.js";
import { RpgIslands } from "../../bundled/skin-rpg-islands/RpgIslands.js";
import { getUiStateStore, useStoredState } from "../src/index.js";
import { composerValue, typeComposer } from "./chat-fixture.js";
import { crewSdk } from "./crew-fixture.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

/** Simulates Core's `<home>/ui-state.json` persisted across app restarts. */
function createCoreUiStorage() {
  const disk = new Map<string, unknown>();
  return {
    disk,
    attach(sdk: TestSdk): void {
      sdk.transport.onInvoke("ui_state_get", () => Object.fromEntries(disk));
      sdk.transport.onInvoke("ui_state_set", (args) => {
        const entries = (args?.entries ?? {}) as Record<string, unknown>;
        const remove = (args?.remove ?? null) as string[] | null;
        if (remove) {
          for (const key of remove) disk.delete(key);
        }
        for (const [k, v] of Object.entries(entries)) {
          disk.set(k, structuredClone(v));
        }
      });
    },
  };
}

describe("UiStateStore & useStoredState", () => {
  it("hydrates from Core, flushes on shutdown events, and lets live edits win over late hydration", async () => {
    const core = createCoreUiStorage();
    core.disk.set("demo-key", { count: 42 });

    const sdk = createTestSdk();
    core.attach(sdk);
    localStorage.clear();

    function Counter() {
      const [val, setVal] = useStoredState("demo-key", { count: 0 }, { debounceMs: 5000 });
      return (
        <button type="button" data-action="inc" onClick={() => setVal((v) => ({ count: v.count + 1 }))}>
          {val.count}
        </button>
      );
    }

    const view = renderWithSdk(<Counter />, sdk);
    expect(need(view.container, '[data-action="inc"]').textContent).toBe("0");

    // Connecting hydrates from Core even when localStorage was empty.
    sdk.transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    await act(async () => {
      await sdk.store.connect();
    });
    expect(need(view.container, '[data-action="inc"]').textContent).toBe("42");

    // Update with long debounce, then trigger Core's shutdown flush event.
    fireEvent.click(need(view.container, '[data-action="inc"]'));
    expect(need(view.container, '[data-action="inc"]').textContent).toBe("43");
    expect(core.disk.get("demo-key")).toEqual({ count: 42 });

    act(() => {
      sdk.transport.emitEvent("bs://ui-state-flush", null);
    });
    await waitFor(() => expect(core.disk.get("demo-key")).toEqual({ count: 43 }));

    // A live edit before hydration resolves must not be overwritten by the stale snapshot.
    const sdk2 = createTestSdk();
    let resolveGet!: (val: Record<string, unknown>) => void;
    sdk2.transport.onInvoke(
      "ui_state_get",
      () => new Promise<Record<string, unknown>>((resolve) => { resolveGet = resolve; }),
    );
    const store2 = getUiStateStore(sdk2.client);
    const pendingHydrate = store2.hydrate();
    store2.set("demo-key", { count: 99 });
    resolveGet({ "demo-key": { count: 43 }, "other-key": "restored" });
    await pendingHydrate;
    expect(store2.get("demo-key", { count: 0 })).toEqual({ count: 99 });
    expect(store2.get("other-key", "")).toBe("restored");

    sdk.store.disconnect();
  });
});

describe("ClassicDashboard UI state restore on relaunch", () => {
  it("stores active topic, right side panel, side widths, sidebar lists, and draft on exit and restores them on next launch", async () => {
    const core = createCoreUiStorage();

    // --- Launch 1 ---
    const sdk1 = crewSdk();
    core.attach(sdk1);
    sdk1.transport.onInvoke("world_get_snapshot", () => sdk1.store.getSnapshot());
    sdk1.transport.onInvoke("catalog_list", () => []);
    sdk1.transport.onInvoke("package_list_all", () => []);
    sdk1.transport.onInvoke("bot_read_workspace", (args) => ({
      bot_id: String(args?.bot_id),
      soul_md: "# Soul",
      agents_md: "# Agents",
      bot_toml: 'name = "Writer"\n',
      recent_memories: [],
    }));
    await sdk1.store.connect();

    const view1 = renderWithSdk(<ClassicDashboard />, sdk1);
    await waitFor(() =>
      expect(view1.container.querySelector('[data-chat-session-id="sess_post"]')).not.toBeNull(),
    );

    // 1. Open a topic, write an unsent draft, open the Bot profile in the right side panel,
    //    fold a sidebar group, resize the left side, and collapse the left side.
    fireEvent.click(need(view1.container, '[data-chat-session-id="sess_post"]'));
    const input1 = need<HTMLElement>(view1.container, '[data-field="chat-input"]');
    typeComposer(input1, "Remember to mention pricing");
    fireEvent.click(need(view1.container, '.dash-stage [data-action="about-bot"]'));
    fireEvent.click(need(view1.container, '[data-toggle-group="bot:bot_main/proj_acme"]'));
    fireEvent.keyDown(need(view1.container, ".dash-sidebar .bs-resize-handle"), { key: "ArrowRight" });
    fireEvent.keyDown(window, { key: "b", code: "KeyB", metaKey: true });

    // Simulate exit: Core emits flush event (or pagehide).
    await act(async () => {
      sdk1.transport.emitEvent("bs://ui-state-flush", null);
      await getUiStateStore(sdk1.client).flush();
    });
    view1.unmount();
    sdk1.store.disconnect();

    // Clear localStorage completely to prove restore comes from Core's persisted ui-state.json!
    localStorage.clear();

    // --- Launch 2 ---
    const sdk2 = crewSdk();
    core.attach(sdk2);
    sdk2.transport.onInvoke("world_get_snapshot", () => sdk2.store.getSnapshot());
    sdk2.transport.onInvoke("catalog_list", () => []);
    sdk2.transport.onInvoke("package_list_all", () => []);
    sdk2.transport.onInvoke("bot_read_workspace", (args) => ({
      bot_id: String(args?.bot_id),
      soul_md: "# Soul",
      agents_md: "# Agents",
      bot_toml: 'name = "Writer"\n',
      recent_memories: [],
    }));

    const view2 = renderWithSdk(<ClassicDashboard />, sdk2);
    await act(async () => {
      await sdk2.store.connect();
    });

    // Active topic, unsent draft, right side panel, left width + collapsed state, and folded group
    // are all restored!
    await waitFor(() =>
      expect(view2.container.querySelector(".bs-chat-topbar h3")?.textContent).toBe(
        "Draft the announcement",
      ),
    );
    expect(composerValue(need<HTMLElement>(view2.container, '[data-field="chat-input"]'))).toBe(
      "Remember to mention pricing",
    );
    expect(view2.container.querySelector('[data-profile="bot_writer"]')).not.toBeNull();
    expect(need(view2.container, ".dash-side-panel").hasAttribute("inert")).toBe(false);
    expect(need(view2.container, ".dash-sidebar").hasAttribute("inert")).toBe(true);
    expect(
      need<HTMLElement>(view2.container, ".dash-shell").style.getPropertyValue("--dash-left"),
    ).toBe("272px");
    expect(
      view2.container.querySelector('[data-group-line="bot:bot_main/proj_acme"]'),
    ).not.toBeNull();

    sdk2.store.disconnect();
  });
});

describe("IronHud and RpgIslands UI state restore", () => {
  it("restores IronHud toolbar state across relaunch", async () => {
    const core = createCoreUiStorage();
    const sdk1 = createTestSdk();
    core.attach(sdk1);
    const view1 = renderWithSdk(<IronHud />, sdk1);
    expect(view1.container.querySelector('[data-testid="hud-popover"]')).not.toBeNull();
    fireEvent.click(need(view1.container, '[data-action="toggle-hud-menu"]'));
    expect(view1.container.querySelector('[data-testid="hud-popover"]')).toBeNull();
    await getUiStateStore(sdk1.client).flush();
    view1.unmount();

    localStorage.clear();
    const sdk2 = createTestSdk();
    core.attach(sdk2);
    sdk2.transport.onInvoke("world_get_snapshot", () => sdk2.store.getSnapshot());
    const view2 = renderWithSdk(<IronHud />, sdk2);
    await act(async () => {
      await sdk2.store.connect();
    });
    expect(view2.container.querySelector('[data-testid="hud-popover"]')).toBeNull();
    expect(callsOf(sdk2, "ui_state_get")).toHaveLength(1);
    sdk2.store.disconnect();
  });

  it("restores RpgIslands active Project island across relaunch", async () => {
    const core = createCoreUiStorage();
    const snapshot = createSampleSnapshot();
    snapshot.projects.push({
      id: "proj_mobile",
      name: "Mobile App",
      node_id: "node_local",
      pending_config_trust: false,
    });

    const sdk1 = createTestSdk();
    sdk1.store.loadSnapshot(snapshot);
    core.attach(sdk1);
    const view1 = renderWithSdk(<RpgIslands />, sdk1);
    fireEvent.click(need(view1.container, '[data-island-project-id="proj_mobile"]'));
    expect(
      need(view1.container, '[data-island-project-id="proj_mobile"]').getAttribute("data-active"),
    ).toBe("true");
    await getUiStateStore(sdk1.client).flush();
    view1.unmount();

    localStorage.clear();
    const sdk2 = createTestSdk();
    sdk2.store.loadSnapshot(snapshot);
    core.attach(sdk2);
    sdk2.transport.onInvoke("world_get_snapshot", () => snapshot);
    const view2 = renderWithSdk(<RpgIslands />, sdk2);
    await act(async () => {
      await sdk2.store.connect();
    });
    expect(
      need(view2.container, '[data-island-project-id="proj_mobile"]').getAttribute("data-active"),
    ).toBe("true");
    sdk2.store.disconnect();
  });
});
