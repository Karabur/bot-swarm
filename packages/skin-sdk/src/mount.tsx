import type { ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserLiveOverlay } from "./components/browser/BrowserLiveOverlay.js";
import { DrawerProvider } from "./drawer/DrawerProvider.js";
import { getDefaultSkinClient, type SkinSdkClient } from "./ipc.js";
import { SkinProvider } from "./sdk-context.js";
import { WorldStore, getDefaultWorldStore } from "./world-store.js";

export interface MountSkinOptions {
  /** IPC client to Core. Default: the client of the host window. */
  client?: SkinSdkClient;
  /** World store. Default: the shared store of the host window. */
  store?: WorldStore;
  /** `false`: do not connect the store to Core (tests and previews). Default: `true`. */
  autoConnect?: boolean;
}

export interface SkinHandle {
  client: SkinSdkClient;
  store: WorldStore;
  /** Removes the skin from the page. */
  unmount: () => void;
}

/**
 * Renders a skin into `container` and connects it to Core. The skin gets the SDK context
 * (`useWorld`, `useSkinClient`) and a drawer (`useDrawer`):
 *
 *   mountSkin(document.getElementById("app"), <MySkin />);
 */
export function mountSkin(
  container: HTMLElement,
  skin: ReactNode,
  options: MountSkinOptions = {},
): SkinHandle {
  const client = options.client ?? getDefaultSkinClient();
  const store = options.store ?? (options.client ? new WorldStore(client) : getDefaultWorldStore());
  const root = createRoot(container);
  root.render(
    <SkinProvider client={client} store={store}>
      <DrawerProvider>
        {skin}
        <BrowserLiveOverlay />
      </DrawerProvider>
    </SkinProvider>,
  );
  if (options.autoConnect !== false) void store.connect();
  return { client, store, unmount: () => root.unmount() };
}
