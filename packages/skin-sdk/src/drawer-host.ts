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

const FOCUSABLE =
  'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])';

/** Focusable elements under `root`, in order, looking into open shadow roots. */
export function focusableElements(root: Element | ShadowRoot): HTMLElement[] {
  const out: HTMLElement[] = [];
  const visit = (node: Element | ShadowRoot): void => {
    for (const child of Array.from(node.children)) {
      const elx = child as HTMLElement;
      if (elx.matches(FOCUSABLE) && !elx.hasAttribute("disabled") && !elx.hidden) {
        out.push(elx);
      }
      if (elx.shadowRoot) visit(elx.shadowRoot);
      visit(elx);
    }
  };
  visit(root);
  return out;
}

/** The focused element, looking into open shadow roots. */
export function deepActiveElement(): Element | null {
  let active: Element | null = document.activeElement;
  while (active?.shadowRoot?.activeElement) {
    active = active.shadowRoot.activeElement;
  }
  return active;
}

/** `node` is `container` or inside it, across shadow-root boundaries. */
function isInside(node: Node | null, container: Node): boolean {
  let cur: Node | null = node;
  while (cur) {
    if (cur === container) return true;
    cur = cur.parentNode ?? (cur instanceof ShadowRoot ? cur.host : null);
  }
  return false;
}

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
  /** Close/replace held back because the open panel has unsaved edits (review-3 U12). */
  private pendingAction: (() => void) | null = null;
  /** Holds the unsaved-changes prompt; updated alone so the open panel is not re-mounted. */
  private guardSlot: HTMLElement | null = null;
  /** The drawer panel while open (focus trap boundary). */
  private dialogEl: HTMLElement | null = null;
  /** Where focus was before the drawer opened; it goes back there on close (review-3 U22). */
  private restoreFocusTo: HTMLElement | null = null;
  private keyListener = (ev: KeyboardEvent): void => {
    if (!this.isOpen) return;
    if (ev.key === "Escape") {
      this.close();
    } else if (ev.key === "Tab") {
      this.trapTab(ev);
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

  /** True when the open panel says it holds unsaved edits (`hasUnsavedChanges()`). */
  private childHasUnsavedChanges(): boolean {
    const child = this.activeChild as
      | (HTMLElement & { hasUnsavedChanges?: () => boolean })
      | null;
    return typeof child?.hasUnsavedChanges === "function" && child.hasUnsavedChanges();
  }

  /** Runs `action` now, or after the user agrees to drop the open panel's unsaved edits. */
  private guardUnsaved(action: () => void): void {
    if (this.isOpen && this.childHasUnsavedChanges()) {
      this.pendingAction = action;
      this.renderGuard();
      return;
    }
    this.pendingAction = null;
    action();
  }

  private openWith(kind: DrawerKind, title: string, content: BsElement): void {
    this.guardUnsaved(() => this.mount(kind, title, content));
  }

  /** Keeps Tab / Shift+Tab inside the open drawer. */
  private trapTab(ev: KeyboardEvent): void {
    const dialog = this.dialogEl;
    if (!dialog) return;
    const items = focusableElements(dialog);
    if (items.length === 0) {
      ev.preventDefault();
      dialog.focus();
      return;
    }
    const first = items[0];
    const last = items[items.length - 1];
    const active = deepActiveElement();
    const inside = isInside(active, dialog);
    if (!inside) {
      ev.preventDefault();
      (ev.shiftKey ? last : first).focus();
    } else if (ev.shiftKey && (active === first || active === dialog)) {
      ev.preventDefault();
      last.focus();
    } else if (!ev.shiftKey && active === last) {
      ev.preventDefault();
      first.focus();
    }
  }

  /**
   * Initial focus goes to the dialog itself: a screen reader reads its title, and Tab moves to
   * its first control. (A control inside the panel would lose focus when the panel re-renders
   * after loading.)
   */
  private focusInitial(): void {
    this.dialogEl?.focus();
  }

  private mount(kind: DrawerKind, title: string, content: BsElement): void {
    if (!this.isOpen) {
      const active = deepActiveElement();
      this.restoreFocusTo =
        active instanceof HTMLElement && !isInside(active, this) ? active : null;
    }
    content.store = this.store;
    content.client = this.client;
    this.isOpen = true;
    this.activeKind = kind;
    this.drawerTitle = title;
    this.activeChild = content;
    this.render();
    // After the panel's own first render.
    queueMicrotask(() => this.focusInitial());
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

  /** Closes the drawer; asks first when the open panel has unsaved edits. */
  close(): void {
    if (!this.isOpen) return;
    this.guardUnsaved(() => this.forceClose());
  }

  /** Closes the drawer without asking (unsaved edits in the open panel are dropped). */
  forceClose(): void {
    if (!this.isOpen) return;
    this.pendingAction = null;
    const prevKind = this.activeKind;
    this.isOpen = false;
    this.activeKind = undefined;
    this.drawerTitle = "";
    this.activeChild = null;
    this.render();
    this.emitEvent("bs-drawer-close", { kind: prevKind });
    const back = this.restoreFocusTo;
    this.restoreFocusTo = null;
    if (back?.isConnected) back.focus();
  }

  protected onStoreUpdate(): void {
    // Do not wipe mounted child element when store updates; child subscribes on its own.
  }

  private renderGuard(): void {
    const slot = this.guardSlot;
    if (!slot) return;
    clearElement(slot);
    const action = this.pendingAction;
    if (!action) return;
    slot.appendChild(
      el(
        "div",
        {
          className: "bs-row",
          attrs: { role: "alert", "data-testid": "drawer-unsaved-guard" },
        },
        [
          el("span", { text: "This panel has unsaved changes. Discard them?" }),
          el("button", {
            className: "bs-btn",
            text: "Discard",
            attrs: { type: "button", "data-action": "discard-unsaved" },
            onClick: () => {
              this.pendingAction = null;
              action();
            },
          }),
          el("button", {
            className: "bs-btn bs-btn-primary",
            text: "Keep editing",
            attrs: { type: "button", "data-action": "keep-editing" },
            onClick: () => {
              this.pendingAction = null;
              this.renderGuard();
            },
          }),
        ],
      ),
    );
  }

  protected render(): void {
    clearElement(this.bodyEl);
    this.guardSlot = null;
    this.dialogEl = null;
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
      attrs: {
        role: "dialog",
        "aria-modal": "true",
        "aria-labelledby": "bs-drawer-title",
        tabindex: "-1",
      },
    });
    this.dialogEl = drawer;
    drawer.appendChild(
      el("div", { className: "bs-header" }, [
        el("h2", {
          className: "bs-title",
          text: this.drawerTitle,
          attrs: { id: "bs-drawer-title" },
        }),
        el("button", {
          className: "bs-btn",
          text: "Close",
          attrs: { type: "button", "data-action": "close-drawer" },
          onClick: () => this.close(),
        }),
      ]),
    );

    this.guardSlot = el("div", { className: "bs-drawer-guard" });
    drawer.appendChild(this.guardSlot);
    this.renderGuard();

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
