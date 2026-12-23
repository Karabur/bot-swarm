import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { BrowserLiveOverlay } from "../src/components/browser/BrowserLiveOverlay.js";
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
});
