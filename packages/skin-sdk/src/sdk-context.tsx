import { createContext, useContext, useMemo, useSyncExternalStore, type ReactNode } from "react";
import { getDefaultSkinClient, type SkinSdkClient } from "./ipc.js";
import { getDefaultWorldStore, type WorldStore } from "./world-store.js";

interface SkinSdk {
  client: SkinSdkClient;
  store: WorldStore;
}

const SdkContext = createContext<SkinSdk | null>(null);

export interface SkinProviderProps {
  /** IPC client to Core. Default: the client of the host window. */
  client?: SkinSdkClient;
  /** World Graph store. Default: the shared store of the host window. */
  store?: WorldStore;
  children: ReactNode;
}

/** Gives the SDK components below it their IPC client and World store. */
export function SkinProvider({ client, store, children }: SkinProviderProps): ReactNode {
  const sdk = useMemo(
    () => ({
      client: client ?? getDefaultSkinClient(),
      store: store ?? getDefaultWorldStore(),
    }),
    [client, store],
  );
  return <SdkContext.Provider value={sdk}>{children}</SdkContext.Provider>;
}

function useSdk(): SkinSdk {
  const sdk = useContext(SdkContext);
  if (!sdk) {
    throw new Error("Skin SDK components and hooks must be inside <SkinProvider> (see mountSkin).");
  }
  return sdk;
}

/** The IPC client to Core. */
export function useSkinClient(): SkinSdkClient {
  return useSdk().client;
}

/** The IPC client to Core, or `null` when rendered outside `<SkinProvider>` (e.g. unit tests). */
export function useOptionalSkinClient(): SkinSdkClient | null {
  return useContext(SdkContext)?.client ?? null;
}

/**
 * The World store. The component that calls this hook renders again after each change of the
 * World, so read what you need from the store during render:
 *
 *   const world = useWorld();
 *   const bots = world.getBots(projectId);
 */
export function useWorld(): WorldStore {
  const { store } = useSdk();
  useSyncExternalStore(store.subscribe, store.getVersion);
  return store;
}
