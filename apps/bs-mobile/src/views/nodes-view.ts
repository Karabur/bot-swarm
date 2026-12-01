import { escapeHtml, isSessionActive, type MobileStore } from "../state.js";
import type { RemoteNodeStatus, VaultLockState, WorldNode } from "../types.js";

function vaultBadgeClass(vaultState: VaultLockState): string {
  switch (vaultState) {
    case "unlocked":
      return "badge badge-online";
    case "locked":
      return "badge badge-warning";
    case "uninitialized":
      return "badge";
  }
}

export interface NodesViewDraft {
  passphraseByNode: Record<string, string>;
}

export function createNodesViewDraft(): NodesViewDraft {
  return { passphraseByNode: {} };
}

export function renderNodesView(
  container: HTMLElement,
  store: MobileStore,
  draft: NodesViewDraft = createNodesViewDraft(),
): void {
  const state = store.getState();
  const statusByNode = new Map<string, RemoteNodeStatus>(
    state.nodeStatuses.map((st) => [st.node_id, st]),
  );

  // Merge snapshot nodes and any status-only entries so newly paired nodes always appear.
  const nodes: WorldNode[] = state.snapshot.nodes.slice();
  for (const st of state.nodeStatuses) {
    if (!nodes.some((n) => n.id === st.node_id)) {
      nodes.push({
        id: st.node_id,
        name: st.node_id,
        online: true,
        os: "linux",
        is_local: false,
        last_seen_ms: null,
      });
    }
  }

  const lockedNodes = nodes.filter(
    (node) => statusByNode.get(node.id)?.vault_state === "locked",
  );

  const lockedSheetsHtml = lockedNodes
    .map((node) => {
      const unsealError = state.unsealErrorByNode[node.id];
      const passVal = draft.passphraseByNode[node.id] ?? "";
      return `
        <section class="card card-warning" data-role="unlock-vault-panel" data-node-id="${escapeHtml(node.id)}">
          <div class="row-between">
            <div>
              <strong>Unlock Vault Required</strong>
              <div class="muted">${escapeHtml(node.name)} (${escapeHtml(node.id)})</div>
            </div>
            <span class="badge badge-warning">locked</span>
          </div>
          <p class="muted" style="margin:8px 0">
            This node's encrypted secret vault is sealed. Enter the passphrase to unseal it over mTLS into server RAM.
          </p>
          ${unsealError ? `<div class="error-banner" data-role="unseal-error">${escapeHtml(unsealError)}</div>` : ""}
          <form class="row" data-form="unseal-vault" data-node-id="${escapeHtml(node.id)}">
            <input
              type="password"
              class="input"
              data-role="vault-passphrase"
              data-node-id="${escapeHtml(node.id)}"
              placeholder="Vault passphrase"
              value="${escapeHtml(passVal)}"
              autocomplete="current-password"
            />
            <button type="submit" class="btn btn-primary" data-action="unseal-vault" data-node-id="${escapeHtml(node.id)}">
              Unlock Vault
            </button>
          </form>
        </section>
      `;
    })
    .join("");

  const nodeCardsHtml =
    nodes.length === 0
      ? `<div class="card"><p class="muted" style="margin:0">No paired nodes yet. Tap <strong>+ Pair Node</strong> to connect your Desktop or Headless server.</p></div>`
      : nodes
          .map((node) => {
            const st = statusByNode.get(node.id);
            const activeCount =
              st?.active_session_count ??
              state.snapshot.sessions.filter(
                (s) => s.node_id === node.id && isSessionActive(s.state),
              ).length;
            const vaultState: VaultLockState = st?.vault_state ?? "uninitialized";
            const paused = st?.paused ?? false;
            const isSelected = state.selectedNodeId === node.id;

            return `
              <article class="card" data-node-card="${escapeHtml(node.id)}">
                <div class="row-between">
                  <div>
                    <div class="row">
                      <strong>${escapeHtml(node.name)}</strong>
                      ${isSelected ? `<span class="badge badge-accent">Active</span>` : ""}
                    </div>
                    <div class="muted mono">${escapeHtml(node.id)}</div>
                  </div>
                  <span class="badge ${node.online ? "badge-online" : "badge-offline"}" data-node-status="${node.online ? "online" : "offline"}">
                    ${node.online ? "online" : "offline"}
                  </span>
                </div>

                <div class="row-wrap" style="margin-top:8px">
                  <span class="badge">${escapeHtml(node.os)}</span>
                  ${node.is_local ? `<span class="badge">desktop</span>` : `<span class="badge">remote</span>`}
                  <span class="badge" data-role="active-sessions">${activeCount} active ${activeCount === 1 ? "session" : "sessions"}</span>
                  <span class="${vaultBadgeClass(vaultState)}" data-vault-state="${escapeHtml(vaultState)}">
                    vault: ${escapeHtml(vaultState)}
                  </span>
                </div>

                <div class="row-between" style="margin-top:11px">
                  <button
                    type="button"
                    class="btn btn-sm"
                    data-action="select-node"
                    data-node-id="${escapeHtml(node.id)}"
                    ${isSelected ? "disabled" : ""}
                  >
                    ${isSelected ? "Selected" : "Switch To Node"}
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm ${paused ? "btn-success" : "btn-danger"}"
                    data-action="toggle-pause"
                    data-node-id="${escapeHtml(node.id)}"
                    data-paused="${paused ? "true" : "false"}"
                  >
                    ${paused ? "Resume Bots" : "Pause All Bots"}
                  </button>
                </div>
              </article>
            `;
          })
          .join("");

  container.innerHTML = `
    <div class="row-between" style="margin-bottom:10px">
      <div>
        <h2 style="margin:0;font-size:18px">Swarm Nodes</h2>
        <div class="muted">${nodes.length} paired ${nodes.length === 1 ? "node" : "nodes"}</div>
      </div>
      <button type="button" class="btn btn-primary btn-sm" data-action="open-pairing">
        + Pair Node
      </button>
    </div>

    ${lockedSheetsHtml}
    ${nodeCardsHtml}
  `;

  container.querySelector('[data-action="open-pairing"]')?.addEventListener("click", () => {
    store.openModal("pairing");
  });

  container.querySelectorAll<HTMLInputElement>('[data-role="vault-passphrase"]').forEach((input) => {
    input.addEventListener("input", () => {
      const nodeId = input.dataset.nodeId;
      if (nodeId) {
        draft.passphraseByNode[nodeId] = input.value;
      }
    });
  });

  container.querySelectorAll<HTMLFormElement>('[data-form="unseal-vault"]').forEach((form) => {
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const nodeId = form.dataset.nodeId;
      if (!nodeId) {
        return;
      }
      const input = form.querySelector<HTMLInputElement>('[data-role="vault-passphrase"]');
      const passphrase = input?.value ?? draft.passphraseByNode[nodeId] ?? "";
      const res = await store.unsealVault(nodeId, passphrase);
      if (res.ok) {
        delete draft.passphraseByNode[nodeId];
      }
    });
  });

  container.querySelectorAll<HTMLButtonElement>('[data-action="toggle-pause"]').forEach((btn) => {
    btn.addEventListener("click", async () => {
      const nodeId = btn.dataset.nodeId;
      if (!nodeId) {
        return;
      }
      const currentlyPaused = btn.dataset.paused === "true";
      await store.setNodePaused(nodeId, !currentlyPaused);
    });
  });

  container.querySelectorAll<HTMLButtonElement>('[data-action="select-node"]').forEach((btn) => {
    btn.addEventListener("click", async () => {
      const nodeId = btn.dataset.nodeId;
      if (!nodeId) {
        return;
      }
      await store.selectNode(nodeId);
    });
  });
}
