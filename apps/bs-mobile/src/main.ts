import { createDefaultRpcTransport } from "./rpc.js";
import { escapeHtml, MobileStore } from "./state.js";
import type { MobileTab } from "./types.js";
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

/**
 * Mounts the fixed-UI Mobile Remote Client shell into `root` and binds reactive `MobileStore` updates.
 */
export function mountMobileApp(
  root: HTMLElement,
  store: MobileStore,
): () => void {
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

    if (state.activeModal === "pairing") {
      renderPairingView(modalHostEl, store, pairingDraft);
    } else if (state.activeModal === "catalog") {
      renderCatalogSheet(modalHostEl, store, catalogDraft);
    } else {
      modalHostEl.innerHTML = "";
    }
  };

  render();
  const unsub = store.subscribe(render);
  return () => {
    unsub();
    root.innerHTML = "";
  };
}

if (typeof document !== "undefined") {
  const appEl = document.getElementById("app");
  if (appEl) {
    const store = new MobileStore(createDefaultRpcTransport());
    mountMobileApp(appEl, store);
    void store.bootstrap();
  }
}
