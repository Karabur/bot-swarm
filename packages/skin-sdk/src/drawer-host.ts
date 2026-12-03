import { BsElement } from "./base-element.js";
import { BsBotWorkspaceEditor } from "./components/bot-workspace-editor.js";
import { BsCatalogLauncher } from "./components/catalog-launcher.js";
import { BsChatPane } from "./components/chat-pane.js";
import { BsContextMountsManager } from "./components/context-mounts-manager.js";
import { BsPackageManager } from "./components/package-manager.js";
import { BsPluginSettingsForm } from "./components/plugin-settings-form.js";
import { BsSessionInspector } from "./components/session-inspector.js";
import { getDefaultSkinClient, type SkinSdkClient } from "./ipc.js";
import type { BotId, ProjectId, SessionId } from "./types.js";
import { clearElement, el } from "./utils/dom.js";
import { getDefaultWorldStore, type WorldStore } from "./world-store.js";

const EXTRA_CSS = `
.bs-backdrop {
  position: fixed;
  inset: 0;
  background: var(--bs-overlay, rgba(5, 7, 11, 0.58));
  display: flex;
  justify-content: flex-end;
  z-index: 9999;
}
.bs-drawer {
  width: min(540px, 92vw);
  height: 100%;
  background: var(--bs-surface, #171a23);
  border-left: 1px solid var(--bs-border, #2c3344);
  display: flex;
  flex-direction: column;
  padding: 14px;
  gap: 10px;
  overflow-y: auto;
}
.bs-drawer-content {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}
`;

export type DrawerKind =
  | "bot_chat"
  | "session_inspector"
  | "workflow_launcher"
  | "bot_editor"
  | "context_manager"
  | "package_manager"
  | "plugin_settings";

export interface DrawerState {
  open: boolean;
  kind?: DrawerKind;
  title?: string;
}

/** `<bs-drawer-host>` — slide-over drawer container spatial skins summon programmatically. */
export class BsDrawerHost extends BsElement {
  static readonly tagName = "bs-drawer-host";

  private isOpen = false;
  private drawerTitle = "";
  private activeKind?: DrawerKind;
  private activeChild: HTMLElement | null = null;
  private keyListener = (ev: KeyboardEvent): void => {
    if (ev.key === "Escape" && this.isOpen) {
      this.close();
    }
  };

  constructor() {
    super(EXTRA_CSS);
  }

  protected onConnect(): void {
    window.addEventListener("keydown", this.keyListener);
  }

  protected onDisconnect(): void {
    window.removeEventListener("keydown", this.keyListener);
  }

  get state(): DrawerState {
    return {
      open: this.isOpen,
      kind: this.activeKind,
      title: this.drawerTitle,
    };
  }

  private openWith(kind: DrawerKind, title: string, content: BsElement): void {
    content.store = this.store;
    content.client = this.client;
    this.isOpen = true;
    this.activeKind = kind;
    this.drawerTitle = title;
    this.activeChild = content;
    this.render();
    this.emitEvent("bs-drawer-open", { kind, title });
  }

  openBotChat(
    botId: BotId,
    opts?: { projectId?: ProjectId; sessionId?: SessionId },
  ): BsChatPane {
    const pane = new BsChatPane();
    pane.mode = "dm";
    pane.botId = botId;
    if (opts?.projectId) pane.projectId = opts.projectId;
    if (opts?.sessionId) pane.sessionId = opts.sessionId;
    this.openWith("bot_chat", `Chat · ${botId}`, pane);
    return pane;
  }

  openSessionInspector(sessionId: SessionId): BsSessionInspector {
    const inspector = new BsSessionInspector();
    inspector.sessionId = sessionId;
    this.openWith("session_inspector", `Session · ${sessionId}`, inspector);
    return inspector;
  }

  openWorkflowLauncher(
    projectId?: ProjectId,
    catalogId?: string,
  ): BsCatalogLauncher {
    const launcher = new BsCatalogLauncher();
    if (projectId) launcher.projectId = projectId;
    if (catalogId) launcher.selectCatalog(catalogId);
    this.openWith("workflow_launcher", "Workflows & Catalogs", launcher);
    return launcher;
  }

  openBotEditor(botId: BotId): BsBotWorkspaceEditor {
    const editor = new BsBotWorkspaceEditor();
    editor.botId = botId;
    this.openWith("bot_editor", `Edit Bot · ${botId}`, editor);
    return editor;
  }

  openContextManager(projectId: ProjectId): BsContextMountsManager {
    const mgr = new BsContextMountsManager();
    mgr.projectId = projectId;
    this.openWith("context_manager", `Context Mounts · ${projectId}`, mgr);
    return mgr;
  }

  openPackageManager(): BsPackageManager {
    const mgr = new BsPackageManager();
    this.openWith("package_manager", "Packages & Overlay", mgr);
    return mgr;
  }

  /** Opens `<bs-plugin-settings-form>` for a plugin's or skin's `[settings]` (e.g. a skin's own). */
  openPluginSettings(pluginId: string, title?: string): BsPluginSettingsForm {
    const form = new BsPluginSettingsForm();
    form.pluginId = pluginId;
    this.openWith("plugin_settings", title ?? `Settings · ${pluginId}`, form);
    return form;
  }

  close(): void {
    if (!this.isOpen) return;
    const prevKind = this.activeKind;
    this.isOpen = false;
    this.activeKind = undefined;
    this.drawerTitle = "";
    this.activeChild = null;
    this.render();
    this.emitEvent("bs-drawer-close", { kind: prevKind });
  }

  protected onStoreUpdate(): void {
    // Do not wipe mounted child element when store updates; child subscribes on its own.
  }

  protected render(): void {
    clearElement(this.bodyEl);
    if (!this.isOpen) {
      return;
    }

    const backdrop = el("div", {
      className: "bs-backdrop",
      attrs: { "data-testid": "drawer-backdrop", "data-drawer-kind": this.activeKind ?? "" },
    });
    backdrop.addEventListener("click", (ev) => {
      if (ev.target === backdrop) {
        this.close();
      }
    });

    const drawer = el("aside", {
      className: "bs-drawer",
      attrs: { role: "dialog", "aria-label": this.drawerTitle },
    });
    drawer.appendChild(
      el("div", { className: "bs-header" }, [
        el("h2", { className: "bs-title", text: this.drawerTitle }),
        el("button", {
          className: "bs-btn",
          text: "Close",
          attrs: { type: "button", "data-action": "close-drawer" },
          onClick: () => this.close(),
        }),
      ]),
    );

    const content = el("div", { className: "bs-drawer-content" });
    if (this.activeChild) {
      content.appendChild(this.activeChild);
    }
    drawer.appendChild(content);
    backdrop.appendChild(drawer);
    this.bodyEl.appendChild(backdrop);
  }
}

/** Programmatic controller wrapping a `<bs-drawer-host>` instance. */
export class DrawerController {
  readonly host: BsDrawerHost;

  constructor(host?: BsDrawerHost, store?: WorldStore, client?: SkinSdkClient) {
    this.host = host ?? new BsDrawerHost();
    this.host.store = store ?? getDefaultWorldStore();
    this.host.client = client ?? getDefaultSkinClient();
  }

  openBotChat(
    botId: BotId,
    opts?: { projectId?: ProjectId; sessionId?: SessionId },
  ): BsChatPane {
    return this.host.openBotChat(botId, opts);
  }

  openSessionInspector(sessionId: SessionId): BsSessionInspector {
    return this.host.openSessionInspector(sessionId);
  }

  openWorkflowLauncher(
    projectId?: ProjectId,
    catalogId?: string,
  ): BsCatalogLauncher {
    return this.host.openWorkflowLauncher(projectId, catalogId);
  }

  openBotEditor(botId: BotId): BsBotWorkspaceEditor {
    return this.host.openBotEditor(botId);
  }

  openContextManager(projectId: ProjectId): BsContextMountsManager {
    return this.host.openContextManager(projectId);
  }

  openPackageManager(): BsPackageManager {
    return this.host.openPackageManager();
  }

  openPluginSettings(pluginId: string, title?: string): BsPluginSettingsForm {
    return this.host.openPluginSettings(pluginId, title);
  }

  close(): void {
    this.host.close();
  }
}
