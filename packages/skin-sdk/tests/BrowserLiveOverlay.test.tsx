import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { BrowserLiveOverlay } from "../src/components/browser/BrowserLiveOverlay.js";
import { ChatPane } from "../src/components/chat/ChatPane.js";
import type {
  BrowserLiveFrame,
  BrowserLiveSnapshot,
  BrowserLiveState,
  BrowserLiveTab,
} from "../src/types.js";
import { callsOf, createTestSdk, hostResult, need, renderWithSdk } from "./harness.js";

function sampleSnapshot(over: Partial<BrowserLiveSnapshot> = {}): BrowserLiveSnapshot {
  return { ...hostResult<BrowserLiveSnapshot>("browser_live_state"), ...over };
}

function sampleTab(over: Partial<BrowserLiveTab> = {}): BrowserLiveTab {
  return { ...sampleSnapshot().tabs[0]!, ...over };
}

function sampleFrame(over: Partial<BrowserLiveFrame> = {}): BrowserLiveFrame {
  return { ...sampleSnapshot().initial_frame!, ...over };
}

describe("<BrowserLiveOverlay>", () => {
  it("renders nothing when no browser is running", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("browser_live_state", () => ({
      tabs: [],
      active_tab_id: null,
      initial_frame: null,
    }));
    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    await waitFor(() => expect(callsOf(sdk, "browser_live_state")).toHaveLength(1));
    expect(view.queryByTestId("browser-live-mini")).toBeNull();
    expect(view.queryByTestId("browser-live-popup")).toBeNull();
  });

  it("shows bottom-right render stream when browser starts, expands on click, and minimizes back", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("browser_live_state", () => ({
      tabs: [],
      active_tab_id: null,
      initial_frame: null,
    }));
    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    await waitFor(() => expect(callsOf(sdk, "browser_live_state")).toHaveLength(1));
    expect(view.queryByTestId("browser-live-mini")).toBeNull();

    // Browser starts: live state + render frame arrive.
    const tab = sampleTab({ url: "https://staging.acme.com/dashboard", title: "Dashboard" });
    const frame = sampleFrame({
      tab_id: tab.tab_id,
      jpeg_b64: "AAAA",
      url: tab.url,
      title: tab.title,
    });
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [tab],
        active_tab_id: tab.tab_id,
      } satisfies BrowserLiveState);
      sdk.transport.emitEvent("bs://browser-live-frame", frame);
    });

    const mini = await view.findByTestId("browser-live-mini");
    const img = need<HTMLImageElement>(mini, "img");
    expect(img.src).toBe("data:image/jpeg;base64,AAAA");
    expect(mini.textContent).toContain("staging.acme.com");

    // Expand icon in top-right of mini view opens centered in-window popup.
    const expandBtn = need<HTMLButtonElement>(mini, '[data-action="expand-browser"]');
    fireEvent.click(expandBtn);

    const popup = await view.findByTestId("browser-live-popup");
    expect(view.queryByTestId("browser-live-mini")).toBeNull();
    expect(popup.getAttribute("role")).toBe("dialog");
    expect(need<HTMLImageElement>(popup, "img").src).toBe("data:image/jpeg;base64,AAAA");

    // Minimize returns to bottom-right corner stream.
    fireEvent.click(need<HTMLButtonElement>(popup, '[data-action="collapse-browser"]'));
    await view.findByTestId("browser-live-mini");
    expect(view.queryByTestId("browser-live-popup")).toBeNull();
  });

  it("takes control, forwards user input & navigation, and hands control back to the Bot", async () => {
    const sdk = createTestSdk();
    const initial = sampleSnapshot();
    const controlledTab = sampleTab({ control: "user" });
    sdk.transport.onInvoke("browser_live_state", () => initial);
    sdk.transport.onInvoke("browser_live_take_control", () => controlledTab);
    sdk.transport.onInvoke("browser_live_release_control", () => ({
      tabs: [sampleTab({ control: "bot" })],
      active_tab_id: "tab_1",
    }));

    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    const mini = await view.findByTestId("browser-live-mini");

    // Clicking "Take control" from the mini view activates control and expands the centered popup.
    fireEvent.click(need<HTMLButtonElement>(mini, '[data-action="take-control"]'));
    await waitFor(() => expect(callsOf(sdk, "browser_live_take_control")).toEqual([{ tab_id: "tab_1" }]));
    const popup = await view.findByTestId("browser-live-popup");
    expect(popup.getAttribute("data-control")).toBe("user");

    // Navigation controls & URL bar work while user has control.
    fireEvent.click(need<HTMLButtonElement>(popup, '[data-action="browser-reload"]'));
    const urlInput = need<HTMLInputElement>(popup, 'input[aria-label="Browser URL"]');
    fireEvent.change(urlInput, { target: { value: "example.com/test" } });
    fireEvent.keyDown(urlInput, { key: "Enter" });

    // Clicking and typing on the live viewport forwards input events.
    const viewport = need<HTMLImageElement>(popup, "img");
    fireEvent.mouseDown(viewport, { clientX: 50, clientY: 40, button: 0 });
    fireEvent.keyDown(viewport, { key: "a", code: "KeyA" });

    await waitFor(() => expect(callsOf(sdk, "browser_live_input").length).toBeGreaterThanOrEqual(4));
    expect(callsOf(sdk, "browser_live_input")).toContainEqual({
      tab_id: "tab_1",
      input: { kind: "reload" },
    });
    expect(callsOf(sdk, "browser_live_input")).toContainEqual({
      tab_id: "tab_1",
      input: { kind: "navigate", url: "https://example.com/test" },
    });

    // Handing control back returns to Bot observation mode.
    fireEvent.click(need<HTMLButtonElement>(popup, '[data-action="release-control"]'));
    await waitFor(() =>
      expect(callsOf(sdk, "browser_live_release_control")).toEqual([
        { tab_id: "tab_1", cancelled: false, user_note: null },
      ]),
    );
    await waitFor(() => expect(popup.getAttribute("data-control")).toBe("bot"));
  });

  it("stops the browser and hides the overlay when Stop is clicked", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("browser_live_state", () => sampleSnapshot());
    sdk.transport.onInvoke("browser_live_stop", () => ({
      tabs: [],
      active_tab_id: null,
    }));

    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    const mini = await view.findByTestId("browser-live-mini");
    fireEvent.click(need<HTMLButtonElement>(mini, '[data-action="stop-browser"]'));

    await waitFor(() =>
      expect(callsOf(sdk, "browser_live_stop")).toEqual([{ profile_id: "prof_bot_bot_main" }]),
    );
    await waitFor(() => expect(view.queryByTestId("browser-live-mini")).toBeNull());
    expect(view.queryByTestId("browser-live-popup")).toBeNull();
  });

  it("expands the in-window popup when Core emits bs://browser-live-expand", async () => {
    const sdk = createTestSdk();
    const takeoverTab = sampleTab({
      control: "user",
      takeover_request_id: "bto_1",
      takeover_reason: "Complete MFA verification",
      takeover_status: "active",
    });
    sdk.transport.onInvoke("browser_live_state", () =>
      sampleSnapshot({ tabs: [takeoverTab], active_tab_id: takeoverTab.tab_id }),
    );
    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    await view.findByTestId("browser-live-mini");

    act(() => {
      sdk.transport.emitEvent("bs://browser-live-expand", {
        tab_id: takeoverTab.tab_id,
        request_id: "bto_1",
      });
    });

    const popup = await view.findByTestId("browser-live-popup");
    expect(need(popup, '[data-testid="browser-takeover-banner"]').textContent).toContain(
      "Complete MFA verification",
    );
  });

  it("minimizes to an inline icon above the chat input without streaming, and restores on click", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("browser_live_state", () => sampleSnapshot());

    const view = renderWithSdk(
      <>
        <ChatPane botId="bot_main" projectId="proj_acme" />
        <BrowserLiveOverlay />
      </>,
      sdk,
    );

    const mini = await view.findByTestId("browser-live-mini");
    expect(view.queryByTestId("browser-live-minimized-dock")).toBeNull();

    // Minimize from the floating preview.
    fireEvent.click(need<HTMLButtonElement>(mini, '[data-action="minimize-browser"]'));

    await waitFor(() => expect(view.queryByTestId("browser-live-mini")).toBeNull());
    expect(view.queryByTestId("browser-live-popup")).toBeNull();
    expect(view.queryByTestId("browser-live-minimized-fallback")).toBeNull();

    const dock = await view.findByTestId("browser-live-minimized-dock");
    const restoreBtn = need<HTMLButtonElement>(dock, '[data-action="restore-browser"]');
    expect(restoreBtn.getAttribute("data-control")).toBe("bot");
    expect(dock.querySelector("img")).toBeNull();

    // The minimized icon sits before (above) the chat input in DOM order.
    const input = need<HTMLTextAreaElement>(view.container, '[data-field="chat-input"]');
    expect(dock.compareDocumentPosition(input) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // Frames emitted while minimized do not restore the preview or render an image.
    act(() => {
      sdk.transport.emitEvent(
        "bs://browser-live-frame",
        sampleFrame({ jpeg_b64: "IGNORED_WHILE_MINIMIZED" }),
      );
    });
    expect(view.queryByTestId("browser-live-mini")).toBeNull();
    expect(dock.querySelector("img")).toBeNull();

    // Clicking the minimized icon restores the live preview and resumes frame updates.
    fireEvent.click(restoreBtn);
    const restored = await view.findByTestId("browser-live-mini");
    expect(view.queryByTestId("browser-live-minimized-dock")).toBeNull();

    act(() => {
      sdk.transport.emitEvent(
        "bs://browser-live-frame",
        sampleFrame({ jpeg_b64: "RESUMED_FRAME" }),
      );
    });
    await waitFor(() =>
      expect(need<HTMLImageElement>(restored, "img").src).toBe(
        "data:image/jpeg;base64,RESUMED_FRAME",
      ),
    );
  });

  it("can minimize from expanded popup, expand on Core event, and reset when browser stops", async () => {
    const sdk = createTestSdk();
    const tab = sampleTab({ control: "user" });
    sdk.transport.onInvoke("browser_live_state", () =>
      sampleSnapshot({ tabs: [tab], active_tab_id: tab.tab_id }),
    );

    const view = renderWithSdk(
      <>
        <ChatPane botId="bot_main" projectId="proj_acme" />
        <BrowserLiveOverlay />
      </>,
      sdk,
    );

    const mini = await view.findByTestId("browser-live-mini");
    fireEvent.click(need<HTMLButtonElement>(mini, '[data-action="expand-browser"]'));
    const popup = await view.findByTestId("browser-live-popup");

    // Minimize directly from expanded popup.
    fireEvent.click(need<HTMLButtonElement>(popup, '[data-action="minimize-browser"]'));
    const dock = await view.findByTestId("browser-live-minimized-dock");
    expect(need(dock, '[data-action="restore-browser"]').getAttribute("data-control")).toBe("user");
    expect(view.queryByTestId("browser-live-popup")).toBeNull();

    // Core expand event overrides minimized state and opens the popup.
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-expand", {
        tab_id: tab.tab_id,
        request_id: null,
      });
    });
    await view.findByTestId("browser-live-popup");
    expect(view.queryByTestId("browser-live-minimized-dock")).toBeNull();

    // Minimize again, then stop the browser via state event -> resets back to mini next time.
    fireEvent.click(need<HTMLButtonElement>(view.container, '[data-action="minimize-browser"]'));
    await view.findByTestId("browser-live-minimized-dock");

    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [],
        active_tab_id: null,
      } satisfies BrowserLiveState);
    });
    await waitFor(() => expect(view.queryByTestId("browser-live-minimized-dock")).toBeNull());

    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [tab],
        active_tab_id: tab.tab_id,
      } satisfies BrowserLiveState);
    });
    await view.findByTestId("browser-live-mini");
  });

  it("renders a minimized icon fallback when no composer dock is mounted", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("browser_live_state", () => sampleSnapshot());

    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    const mini = await view.findByTestId("browser-live-mini");

    fireEvent.click(need<HTMLButtonElement>(mini, '[data-action="minimize-browser"]'));
    const fallback = await view.findByTestId("browser-live-minimized-fallback");
    expect(fallback.querySelector("img")).toBeNull();

    fireEvent.click(need<HTMLButtonElement>(fallback, '[data-action="restore-browser"]'));
    await view.findByTestId("browser-live-mini");
    expect(view.queryByTestId("browser-live-minimized-fallback")).toBeNull();
  });

  it("follows newly active tabs when the Bot does more browsing instead of staying frozen on the old tab", async () => {
    const sdk = createTestSdk();
    const tab1 = sampleTab({ tab_id: "tab_1", url: "https://site-a.example", title: "Site A" });
    const tab2 = sampleTab({ tab_id: "tab_2", url: "https://site-b.example", title: "Site B" });
    sdk.transport.onInvoke("browser_live_state", () =>
      sampleSnapshot({
        tabs: [tab1],
        active_tab_id: tab1.tab_id,
        initial_frame: sampleFrame({ tab_id: "tab_1", jpeg_b64: "FRAME_A", url: tab1.url }),
      }),
    );

    const view = renderWithSdk(<BrowserLiveOverlay />, sdk);
    const mini = await view.findByTestId("browser-live-mini");
    expect(mini.textContent).toContain("site-a.example");
    expect(need<HTMLImageElement>(mini, "img").src).toBe("data:image/jpeg;base64,FRAME_A");

    // Bot opens a second tab while the first tab is still open: preview must switch to tab_2.
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [tab1, tab2],
        active_tab_id: tab2.tab_id,
      } satisfies BrowserLiveState);
      sdk.transport.emitEvent(
        "bs://browser-live-frame",
        sampleFrame({ tab_id: "tab_2", jpeg_b64: "FRAME_B", url: tab2.url, title: tab2.title }),
      );
    });

    await waitFor(() => expect(mini.textContent).toContain("site-b.example"));
    await waitFor(() =>
      expect(need<HTMLImageElement>(mini, "img").src).toBe("data:image/jpeg;base64,FRAME_B"),
    );
  });

  it("auto-minimizes to a grayed-out icon when suspended and auto-expands on new browsing unless manually minimized", async () => {
    const sdk = createTestSdk();
    const runningTab = sampleTab({
      tab_id: "tab_1",
      url: "https://docs.example",
      suspended: false,
    });
    const suspendedTab = sampleTab({
      tab_id: "tab_1",
      url: "https://docs.example",
      suspended: true,
    });
    sdk.transport.onInvoke("browser_live_state", () =>
      sampleSnapshot({ tabs: [runningTab], active_tab_id: runningTab.tab_id }),
    );
    sdk.transport.onInvoke("browser_live_resume", () => ({
      tabs: [runningTab],
      active_tab_id: runningTab.tab_id,
    }));

    const view = renderWithSdk(
      <>
        <ChatPane botId="bot_main" projectId="proj_acme" />
        <BrowserLiveOverlay />
      </>,
      sdk,
    );

    // 1. Active browsing shows preview.
    await view.findByTestId("browser-live-mini");

    // 2. Bot finishes browsing -> suspended state auto-minimizes to grayed-out icon above input.
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [suspendedTab],
        active_tab_id: suspendedTab.tab_id,
      } satisfies BrowserLiveState);
    });
    await waitFor(() => expect(view.queryByTestId("browser-live-mini")).toBeNull());
    const dock = await view.findByTestId("browser-live-minimized-dock");
    const btn = need<HTMLButtonElement>(dock, '[data-action="restore-browser"]');
    expect(btn.getAttribute("data-suspended")).toBe("true");
    expect(dock.querySelector("img")).toBeNull();

    // 3. Bot starts new browsing -> auto-expands back to preview because user did NOT manually minimize.
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [runningTab],
        active_tab_id: runningTab.tab_id,
      } satisfies BrowserLiveState);
    });
    const autoExpanded = await view.findByTestId("browser-live-mini");
    expect(view.queryByTestId("browser-live-minimized-dock")).toBeNull();

    // 4. User manually minimizes -> stays minimized across suspend and subsequent new browsing.
    fireEvent.click(need<HTMLButtonElement>(autoExpanded, '[data-action="minimize-browser"]'));
    const manualDock = await view.findByTestId("browser-live-minimized-dock");
    expect(need(manualDock, '[data-action="restore-browser"]').getAttribute("data-suspended")).toBe(
      "false",
    );

    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [suspendedTab],
        active_tab_id: suspendedTab.tab_id,
      } satisfies BrowserLiveState);
    });
    await waitFor(() =>
      expect(need(manualDock, '[data-action="restore-browser"]').getAttribute("data-suspended")).toBe(
        "true",
      ),
    );

    // Bot starts new browsing again: MUST stay minimized (animated colored icon), NOT auto-expand!
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [runningTab],
        active_tab_id: runningTab.tab_id,
      } satisfies BrowserLiveState);
    });
    await waitFor(() =>
      expect(need(manualDock, '[data-action="restore-browser"]').getAttribute("data-suspended")).toBe(
        "false",
      ),
    );
    expect(view.queryByTestId("browser-live-mini")).toBeNull();

    // 5. Clicking the grayed-out suspended icon resumes the browser via IPC and restores preview.
    act(() => {
      sdk.transport.emitEvent("bs://browser-live-state", {
        tabs: [suspendedTab],
        active_tab_id: suspendedTab.tab_id,
      } satisfies BrowserLiveState);
    });
    await waitFor(() =>
      expect(need(manualDock, '[data-action="restore-browser"]').getAttribute("data-suspended")).toBe(
        "true",
      ),
    );
    fireEvent.click(need<HTMLButtonElement>(manualDock, '[data-action="restore-browser"]'));
    await waitFor(() =>
      expect(callsOf(sdk, "browser_live_resume")).toEqual([{ tab_id: "tab_1" }]),
    );
    await view.findByTestId("browser-live-mini");
  });
});
