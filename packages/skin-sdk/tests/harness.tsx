// Shared set-up for component tests: a mock IPC transport, a client and a World store, and a
// render function that puts a component inside <SkinProvider>.
import { render, type RenderResult } from "@testing-library/react";
import type { ReactNode } from "react";
import responsesJson from "../contract/responses.json";
import { DrawerProvider } from "../src/drawer/DrawerProvider.js";
import { SkinSdkClient, setSkinIpcTransport } from "../src/ipc.js";
import { SkinProvider } from "../src/sdk-context.js";
import { WorldStore } from "../src/world-store.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

export interface TestSdk {
  transport: MockIpcTransport;
  client: SkinSdkClient;
  store: WorldStore;
}

/** A fresh transport, client and store. The store holds the sample snapshot. */
export function createTestSdk(): TestSdk {
  const transport = new MockIpcTransport();
  setSkinIpcTransport(transport);
  const client = new SkinSdkClient(transport);
  const store = new WorldStore(client);
  store.loadSnapshot(createSampleSnapshot());
  return { transport, client, store };
}

/**
 * Renders `ui` the way `mountSkin` does: inside a `<SkinProvider>` that uses the test client
 * and store, and a `<DrawerProvider>`. The result's `rerender(ui)` keeps both.
 */
export function renderWithSdk(ui: ReactNode, sdk: TestSdk): RenderResult {
  return render(ui, {
    wrapper: ({ children }) => (
      <SkinProvider client={sdk.client} store={sdk.store}>
        <DrawerProvider>{children}</DrawerProvider>
      </SkinProvider>
    ),
  });
}

/** The arguments of each call of the Core command `cmd` so far. */
export function callsOf(sdk: TestSdk, cmd: string): Array<Record<string, unknown> | undefined> {
  return sdk.transport.calls.filter((c) => c.cmd === cmd).map((c) => c.args);
}

/** The element that matches `selector` under `root`. Throws when there is none. */
export function need<T extends Element>(root: ParentNode, selector: string): T {
  const found = root.querySelector<T>(selector);
  if (!found) throw new Error(`missing ${selector}`);
  return found;
}

/** A result of the real host for `cmd` (`contract/responses.json`, generated from the Rust code). */
export function hostResult<T>(cmd: string): T {
  const { responses } = responsesJson as unknown as { responses: Record<string, unknown> };
  if (!(cmd in responses)) throw new Error(`unknown hostResult command: ${cmd}`);
  return structuredClone(responses[cmd]) as T;
}
