// Shared set-up for component tests: a mock IPC transport, a client and a World store, and a
// render function that puts a component inside <SkinProvider>.
import { render, type RenderResult } from "@testing-library/react";
import type { ReactNode } from "react";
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

/** Renders `ui` inside a `<SkinProvider>` that uses the test client and store. */
export function renderWithSdk(ui: ReactNode, sdk: TestSdk): RenderResult {
  return render(
    <SkinProvider client={sdk.client} store={sdk.store}>
      {ui}
    </SkinProvider>,
  );
}
