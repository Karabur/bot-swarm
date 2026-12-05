import "./theme.css";
import "./styles/base.css";

export * from "./types.js";
export * from "./ipc.js";
export * from "./world-store.js";
export * from "./base-element.js";
export * from "./drawer-host.js";
export * from "./utils/dom.js";
export * from "./utils/icons.js";
export * from "./utils/markdown.js";
export * from "./utils/channels.js";
export * from "./utils/errors.js";

// React API. The custom elements below are being replaced by these components.
export * from "./sdk-context.js";
export { mountSkin, type MountSkinOptions, type SkinHandle } from "./mount.js";
export { DrawerProvider, useDrawer, type DrawerApi } from "./drawer/DrawerProvider.js";
export type { DrawerRequest } from "./drawer/drawer-request.js";
export { useLoad, type LoadState } from "./hooks/useLoad.js";
export { useDismiss } from "./hooks/useDismiss.js";
export { usePrefersReducedMotion } from "./hooks/usePrefersReducedMotion.js";
export { Icon, ProviderLogo } from "./ui/Icon.js";
export { Markdown } from "./ui/Markdown.js";
export { StatusDot } from "./ui/StatusDot.js";
export { BotRoster, type BotRosterProps } from "./components/BotRoster.js";
export {
  NodeProjectSwitcher,
  type NodeProjectSwitcherProps,
} from "./components/switcher/NodeProjectSwitcher.js";
export {
  ProjectCreateDialog,
  type ProjectCreateDialogProps,
} from "./components/project-create/ProjectCreateDialog.js";
export {
  PluginSettingsForm,
  type PluginSettingsFormProps,
} from "./components/plugin-settings/PluginSettingsForm.js";
export { PackageManager } from "./components/packages/PackageManager.js";
export {
  CatalogLauncher,
  type CatalogLauncherProps,
} from "./components/catalog/CatalogLauncher.js";
export {
  ContextMountsManager,
  type ContextMountsManagerProps,
} from "./components/context-mounts/ContextMountsManager.js";
export {
  BotWorkspaceEditor,
  type BotWorkspaceEditorProps,
} from "./components/bot-editor/BotWorkspaceEditor.js";
export {
  WorkflowDagView,
  type WorkflowDagViewProps,
} from "./components/dag/WorkflowDagView.js";
export {
  SessionInspector,
  type SessionInspectorProps,
} from "./components/inspector/SessionInspector.js";
export {
  ActiveSessionsRail,
  type ActiveSessionsRailProps,
} from "./components/rail/ActiveSessionsRail.js";
export { ChatPane, type ChatPaneProps } from "./components/chat/ChatPane.js";

export { BsNodeProjectSwitcher } from "./components/node-project-switcher.js";
export { BsContextMountsManager } from "./components/context-mounts-manager.js";
export { BsBotRoster } from "./components/bot-roster.js";
export { BsBotWorkspaceEditor } from "./components/bot-workspace-editor.js";
export { BsChatPane, type ChatDelivery, type ChatMode } from "./components/chat-pane.js";
export { BsActiveSessionsRail } from "./components/active-sessions-rail.js";
export { BsSessionInspector } from "./components/session-inspector.js";
export { BsCatalogLauncher } from "./components/catalog-launcher.js";
export { BsWorkflowDagView } from "./components/workflow-dag-view.js";
export { BsPluginSettingsForm } from "./components/plugin-settings-form.js";
export { BsPackageManager } from "./components/package-manager.js";
export {
  BsProjectCreateDialog,
  projectIdFromName,
} from "./components/project-create-dialog.js";

import { BsActiveSessionsRail } from "./components/active-sessions-rail.js";
import { BsBotRoster } from "./components/bot-roster.js";
import { BsBotWorkspaceEditor } from "./components/bot-workspace-editor.js";
import { BsCatalogLauncher } from "./components/catalog-launcher.js";
import { BsChatPane } from "./components/chat-pane.js";
import { BsContextMountsManager } from "./components/context-mounts-manager.js";
import { BsNodeProjectSwitcher } from "./components/node-project-switcher.js";
import { BsPackageManager } from "./components/package-manager.js";
import { BsPluginSettingsForm } from "./components/plugin-settings-form.js";
import { BsProjectCreateDialog } from "./components/project-create-dialog.js";
import { BsSessionInspector } from "./components/session-inspector.js";
import { BsWorkflowDagView } from "./components/workflow-dag-view.js";
import { BsDrawerHost, DrawerController } from "./drawer-host.js";
import { SkinSdkClient, getDefaultSkinClient } from "./ipc.js";
import { WorldStore, getDefaultWorldStore } from "./world-store.js";

const ELEMENTS: Array<{ tagName: string; ctor: CustomElementConstructor }> = [
  { tagName: BsDrawerHost.tagName, ctor: BsDrawerHost },
  { tagName: BsNodeProjectSwitcher.tagName, ctor: BsNodeProjectSwitcher },
  { tagName: BsContextMountsManager.tagName, ctor: BsContextMountsManager },
  { tagName: BsBotRoster.tagName, ctor: BsBotRoster },
  { tagName: BsBotWorkspaceEditor.tagName, ctor: BsBotWorkspaceEditor },
  { tagName: BsChatPane.tagName, ctor: BsChatPane },
  { tagName: BsActiveSessionsRail.tagName, ctor: BsActiveSessionsRail },
  { tagName: BsSessionInspector.tagName, ctor: BsSessionInspector },
  { tagName: BsCatalogLauncher.tagName, ctor: BsCatalogLauncher },
  { tagName: BsWorkflowDagView.tagName, ctor: BsWorkflowDagView },
  { tagName: BsPluginSettingsForm.tagName, ctor: BsPluginSettingsForm },
  { tagName: BsPackageManager.tagName, ctor: BsPackageManager },
  { tagName: BsProjectCreateDialog.tagName, ctor: BsProjectCreateDialog },
];

/** Registers all `<bs-*>` custom elements in `customElements` (idempotent). */
export function registerAllSkinSdkElements(): void {
  if (typeof customElements === "undefined") return;
  for (const entry of ELEMENTS) {
    if (!customElements.get(entry.tagName)) {
      customElements.define(entry.tagName, entry.ctor);
    }
  }
}

export interface SkinSdkHandle {
  client: SkinSdkClient;
  store: WorldStore;
  drawer: DrawerController;
}

/** Convenience bootstrapper for skins: registers `<bs-*>` elements and wires store + drawer controller. */
export function createSkinSdk(opts?: {
  client?: SkinSdkClient;
  store?: WorldStore;
  drawerHost?: BsDrawerHost;
}): SkinSdkHandle {
  registerAllSkinSdkElements();
  const client = opts?.client ?? getDefaultSkinClient();
  const store = opts?.store ?? getDefaultWorldStore();
  const drawer = new DrawerController(opts?.drawerHost, store, client);
  return { client, store, drawer };
}
