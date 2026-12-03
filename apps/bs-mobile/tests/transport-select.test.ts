// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { startMobileApp } from "../src/main.js";
import {
  createDefaultRpcTransport,
  devMockEnabled,
  MISSING_TAURI_MESSAGE,
  MockMobileRpcTransport,
  TauriMobileRpcTransport,
  UnavailableMobileRpcTransport,
} from "../src/rpc.js";

type TauriWindow = { __TAURI__?: unknown };

describe("transport selection (review-3 U25)", () => {
  afterEach(() => {
    delete (window as unknown as TauriWindow).__TAURI__;
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("uses Tauri when the runtime is there", () => {
    (window as unknown as TauriWindow).__TAURI__ = { core: { invoke: vi.fn() } };
    expect(createDefaultRpcTransport()).toBeInstanceOf(TauriMobileRpcTransport);
  });

  it("never falls back to the mock without the dev flag", async () => {
    expect(devMockEnabled()).toBe(false);
    const transport = createDefaultRpcTransport();
    expect(transport).toBeInstanceOf(UnavailableMobileRpcTransport);
    // Pairing must fail loudly instead of "succeeding" against a fake.
    await expect(transport.pairNode("bspair://h:1?fp=a")).rejects.toThrow(
      "native bridge",
    );
    await expect(transport.getWorldSnapshot()).rejects.toThrow(MISSING_TAURI_MESSAGE);
  });

  it("uses the mock only when the dev flag allows it", () => {
    vi.spyOn(console, "warn").mockImplementation(() => undefined);
    expect(createDefaultRpcTransport({ allowMock: true })).toBeInstanceOf(
      MockMobileRpcTransport,
    );
  });

  it("the app shows a clear error instead of an empty shell", () => {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const store = startMobileApp(root);
    expect(store).toBeNull();
    const alert = root.querySelector('[data-role="transport-unavailable"]');
    expect(alert?.textContent).toContain("Cannot connect");
    expect(alert?.textContent).toContain("window.__TAURI__ is missing");
    expect(root.querySelector('[data-role="tabbar"]')).toBeNull();
  });
});
