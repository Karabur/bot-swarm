import {
  createDefaultRpcTransport,
  type MobileRpcTransport,
  UnavailableMobileRpcTransport,
} from "./rpc.js";
import { escapeHtml, MobileStore, type MobileState, type StoreChange } from "./state.js";
import type { MobileTab } from "./types.js";
import { repaintPreservingUi } from "./ui-preserve.js";
import {
  createApprovalInboxDraft,
  renderApprovalInboxView,
} from "./views/approval-inbox-view.js";
import {
  createCatalogSheetDraft,
  renderCatalogSheet,
  resetCatalogSheetDraft,
} from "./views/catalog-sheet.js";
import {
  createNodesViewDraft,
  renderNodesView,
} from "./views/nodes-view.js";
import {
  createPairingDraft,
  renderPairingView,
} from "./views/pairing-view.js";
import {
  createProjectChatDraft,
  renderProjectChatView,
} from "./views/project-chat-view.js";
import {
  createTasksMonitorDraft,
  renderTasksMonitorView,
} from "./views/tasks-monitor-view.js";

export interface MountOptions {
  /**
   * How long streamed World changes are batched before one repaint. The user's own actions
   * repaint at once.
   */
  worldRenderDelayMs?: number;
}

const DEFAULT_WORLD_RENDER_DELAY_MS = 100;

/** A string that changes only when one of `parts` changes. */
function joinKey(parts: string[]): string {
  return parts.join("\u0001");
}

/**
 * The state a tab view reads. When none of it changed, the view is not repainted, so a stream
 * of session or flow updates leaves the chat composer alone (review-3 U15). The chat view
 * reads only names and ids of Nodes, Projects and Bots, not their live state.
 */
function viewDeps(tab: MobileTab, state: MobileState): unknown[] {
  const snap = state.snapshot;
  switch (tab) {
    case "chat":
      return [
        joinKey(snap.nodes.map((n) => `${n.id}:${n.name}`)),
        joinKey(snap.projects.map((p) => `${p.id}:${p.node_id}:${p.name}`)),
        joinKey(snap.bots.map((b) => `${b.id}:${b.node_id}:${b.project_id ?? ""}:${b.name}`)),
        state.messagesByChannel,
        state.selectedNodeId,
        state.selectedProjectId,
        state.selectedChannel,
      ];
    case "tasks":
      return [snap.nodes, snap.sessions, snap.subagents];
    case "approvals":
      return [snap.nodes, state.approvals];
    case "nodes":
      return [
        snap.nodes,
        snap.sessions,
        state.nodeStatuses,
        state.selectedNodeId,
        state.unsealErrorByNode,
      ];
  }
}

function modalDeps(state: MobileState): unknown[] {
  if (state.activeModal === "catalog") {
    return [
      state.selectedNodeId,
      state.selectedProjectId,
      state.snapshot.nodes,
      state.snapshot.projects,
      state.snapshot.bots,
    ];
  }
  return [];
}

function sameDeps(a: unknown[] | null, b: unknown[]): boolean {
  return a !== null && a.length === b.length && a.every((v, i) => v === b[i]);
}

/**
 * Mounts the fixed-UI Mobile Remote Client shell into `root` and binds reactive `MobileStore` updates.
 */
export function mountMobileApp(
  root: HTMLElement,
  store: MobileStore,
  options: MountOptions = {},
): () => void {
  const worldDelayMs = options.worldRenderDelayMs ?? DEFAULT_WORLD_RENDER_DELAY_MS;
  const pairingDraft = createPairingDraft();
  const nodesDraft = createNodesViewDraft();
  const approvalDraft = createApprovalInboxDraft();
  const chatDraft = createProjectChatDraft();
  const tasksDraft = createTasksMonitorDraft();
  const catalogDraft = createCatalogSheetDraft();

  let prevModal = store.getState().activeModal;

  root.innerHTML = `
    <div class="mobile-shell">
      <header class="mobile-topbar" data-role="topbar"></header>
      <main class="mobile-content">
        <div data-role="banners"></div>
        <div data-role="view-host"></div>
      </main>
      <nav class="bottom-tabbar" aria-label="Primary navigation" data-role="tabbar"></nav>
      <div data-role="modal-host"></div>
    </div>
  `;

  const topbarEl = root.querySelector<HTMLElement>('[data-role="topbar"]')!;
  const bannersEl = root.querySelector<HTMLElement>('[data-role="banners"]')!;
  const viewHostEl = root.querySelector<HTMLElement>('[data-role="view-host"]')!;
  const tabbarEl = root.querySelector<HTMLElement>('[data-role="tabbar"]')!;
  const modalHostEl = root.querySelector<HTMLElement>('[data-role="modal-host"]')!;
  const contentEl = root.querySelector<HTMLElement>(".mobile-content")!;

  let lastTab: MobileTab | null = null;
  let lastViewDeps: unknown[] | null = null;
  let lastModal: MobileState["activeModal"] | undefined;
  let lastModalDeps: unknown[] | null = null;

  const render = (): void => {
    const state = store.getState();
    const selectedNode = store.getSelectedNode();
    const runningTasks = store.getRunningTaskCount();
    const pendingApprovals = store.getPendingApprovalCount();
    const lockedVaults = store.getLockedVaultCount();

    if (prevModal !== state.activeModal && state.activeModal !== "catalog") {
      resetCatalogSheetDraft(catalogDraft);
    }
    prevModal = state.activeModal;

    topbarEl.innerHTML = `
      <div class="row">
        <span class="mobile-topbar-title">Bot Swarm</span>
        ${
          selectedNode
            ? `<span class="badge ${selectedNode.online ? "badge-online" : "badge-offline"}">${escapeHtml(selectedNode.name)}</span>`
            : `<span class="badge">Unpaired</span>`
        }
      </div>
      <div class="row">
        ${
          lockedVaults > 0
            ? `<button type="button" class="badge badge-warning" data-action="jump-nodes-vault">${lockedVaults} Vault Locked</button>`
            : ""
        }
        <button type="button" class="btn btn-sm" data-action="sync-all">Sync</button>
      </div>
    `;

    topbarEl
      .querySelector('[data-action="jump-nodes-vault"]')
      ?.addEventListener("click", () => {
        store.setActiveTab("nodes");
      });

    topbarEl
      .querySelector('[data-action="sync-all"]')
      ?.addEventListener("click", () => {
        void store.refreshAll();
      });

    bannersEl.innerHTML = `
      ${
        state.errorMessage
          ? `<div class="error-banner row-between" data-role="global-error"><span>${escapeHtml(state.errorMessage)}</span><button type="button" class="btn btn-sm" data-action="dismiss-banner">×</button></div>`
          : ""
      }
      ${
        state.statusBanner
          ? `<div class="status-banner row-between" data-role="global-status"><span>${escapeHtml(state.statusBanner)}</span><button type="button" class="btn btn-sm" data-action="dismiss-banner">×</button></div>`
          : ""
      }
    `;

    bannersEl
      .querySelectorAll('[data-action="dismiss-banner"]')
      .forEach((btn) => {
        btn.addEventListener("click", () => {
          store.clearMessagesBanner();
        });
      });

    // Repaint the tab view only when its inputs changed, and keep focus, caret and scroll.
    const deps = viewDeps(state.activeTab, state);
    if (state.activeTab !== lastTab || !sameDeps(lastViewDeps, deps)) {
      const tabChanged = state.activeTab !== lastTab;
      lastTab = state.activeTab;
      lastViewDeps = deps;
      const paint = (): void => {
        switch (state.activeTab) {
          case "chat":
            renderProjectChatView(viewHostEl, store, chatDraft);
            break;
          case "tasks":
            renderTasksMonitorView(viewHostEl, store, tasksDraft);
            break;
          case "approvals":
            renderApprovalInboxView(viewHostEl, store, approvalDraft);
            break;
          case "nodes":
            renderNodesView(viewHostEl, store, nodesDraft);
            break;
        }
      };
      if (tabChanged) {
        paint();
      } else {
        repaintPreservingUi(viewHostEl, paint, [contentEl]);
      }
    }

    const tabs: Array<{
      id: MobileTab;
      label: string;
      badge?: number;
      warn?: boolean;
    }> = [
      { id: "chat", label: "Chat" },
      { id: "tasks", label: "Tasks", badge: runningTasks },
      { id: "approvals", label: "Approvals", badge: pendingApprovals },
      { id: "nodes", label: "Nodes", badge: lockedVaults, warn: true },
    ];

    tabbarEl.innerHTML = tabs
      .map((t) => {
        const badgeHtml =
          t.badge && t.badge > 0
            ? `<span class="tab-badge ${t.warn ? "tab-badge-warn" : ""}" data-tab-badge="${t.id}">${t.badge}</span>`
            : "";
        return `
          <button
            type="button"
            class="tab-btn ${state.activeTab === t.id ? "active" : ""}"
            data-tab="${t.id}"
          >
            <span>${escapeHtml(t.label)}</span>
            ${badgeHtml}
          </button>
        `;
      })
      .join("");

    tabbarEl.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const tab = btn.dataset.tab as MobileTab | undefined;
        if (tab) {
          store.setActiveTab(tab);
        }
      });
    });

    const mDeps = modalDeps(state);
    if (state.activeModal !== lastModal || !sameDeps(lastModalDeps, mDeps)) {
      const modalChanged = state.activeModal !== lastModal;
      lastModal = state.activeModal;
      lastModalDeps = mDeps;
      const paint = (): void => {
        if (state.activeModal === "pairing") {
          renderPairingView(modalHostEl, store, pairingDraft);
        } else if (state.activeModal === "catalog") {
          renderCatalogSheet(modalHostEl, store, catalogDraft);
        } else {
          modalHostEl.innerHTML = "";
        }
      };
      if (modalChanged) {
        paint();
      } else {
        repaintPreservingUi(modalHostEl, paint);
      }
    }
  };

  // The user's own actions repaint at once; streamed World changes are batched into one
  // repaint per `worldDelayMs`.
  let worldTimer: ReturnType<typeof setTimeout> | null = null;
  const cancelWorldTimer = (): void => {
    if (worldTimer !== null) {
      clearTimeout(worldTimer);
      worldTimer = null;
    }
  };
  const onChange = (change: StoreChange): void => {
    if (change === "ui") {
      cancelWorldTimer();
      render();
      return;
    }
    if (worldTimer === null) {
      worldTimer = setTimeout(() => {
        worldTimer = null;
        render();
      }, worldDelayMs);
    }
  };

  render();
  const unsub = store.subscribe(onChange);
  return () => {
    unsub();
    cancelWorldTimer();
    root.innerHTML = "";
  };
}

/**
 * Shows why the app cannot work (no Tauri runtime and no dev mock) instead of an empty shell
 * that looks connected (review-3 U25).
 */
export function renderTransportUnavailable(root: HTMLElement, reason: string): void {
  root.innerHTML = `
    <div class="mobile-shell">
      <main class="mobile-content">
        <div class="error-banner" role="alert" data-role="transport-unavailable">
          <strong>Cannot connect</strong>
          <p style="margin:6px 0 0">${escapeHtml(reason)}</p>
        </div>
      </main>
    </div>
  `;
}

/** Starts the app in `appEl` with the default transport. */
export function startMobileApp(
  appEl: HTMLElement,
  transport: MobileRpcTransport = createDefaultRpcTransport(),
): MobileStore | null {
  if (transport instanceof UnavailableMobileRpcTransport) {
    renderTransportUnavailable(appEl, transport.reason);
    return null;
  }
  const store = new MobileStore(transport);
  mountMobileApp(appEl, store);
  void store.bootstrap();
  return store;
}

if (typeof document !== "undefined") {
  const appEl = document.getElementById("app");
  if (appEl) {
    startMobileApp(appEl);
  }
}
