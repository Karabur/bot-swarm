import {
  escapeHtml,
  formatShortSha,
  formatTime,
  type MobileStore,
} from "../state.js";
import type { PermissionDelta, RemotePendingChangeRequest } from "../types.js";
import { errorText, markView, rerenderIfShown } from "./view-utils.js";

function renderUnifiedDiff(diffText: string): string {
  if (!diffText.trim()) {
    return `<div class="muted">No diff lines attached.</div>`;
  }
  const lines = diffText.split("\n").map((line) => {
    let cls = "diff-line";
    if (line.startsWith("+") && !line.startsWith("+++")) {
      cls += " diff-add";
    } else if (line.startsWith("-") && !line.startsWith("---")) {
      cls += " diff-del";
    } else if (line.startsWith("@@")) {
      cls += " diff-hunk";
    }
    return `<span class="${cls}">${escapeHtml(line)}</span>`;
  });
  return `<div class="diff-box" data-role="diff-viewer">${lines.join("")}</div>`;
}

function renderPermissionDeltaPills(delta: PermissionDelta | undefined): string {
  if (!delta) {
    return "";
  }
  const pills: string[] = [];
  const pushPills = (
    items: string[] | undefined,
    prefix: string,
    danger: boolean,
  ): void => {
    for (const item of items ?? []) {
      pills.push(
        `<span class="badge ${danger ? "pill-danger" : ""}" data-permission-pill="${escapeHtml(prefix)}">${escapeHtml(prefix)}: ${escapeHtml(item)}</span>`,
      );
    }
  };

  pushPills(delta.added_exec, "+exec", true);
  pushPills(delta.added_net, "+net", true);
  pushPills(delta.added_fs, "+fs", true);
  pushPills(delta.added_secrets, "+secret", true);
  pushPills(delta.added_agents, "+agent tools for", true);
  pushPills(delta.added_sandbox, "+sandbox", true);
  pushPills(delta.removed_exec, "-exec", false);
  pushPills(delta.removed_net, "-net", false);
  pushPills(delta.removed_fs, "-fs", false);
  pushPills(delta.removed_secrets, "-secret", false);
  pushPills(delta.removed_agents, "-agent tools for", false);
  pushPills(delta.removed_sandbox, "-sandbox", false);

  if (pills.length === 0) {
    return `<span class="badge">No permission delta</span>`;
  }
  return `<div class="row-wrap" data-role="permission-delta-pills">${pills.join("")}</div>`;
}

export interface ApprovalInboxDraft {
  noteByReqId: Record<string, string>;
  /** The decision in flight per request; both buttons are disabled until it ends. */
  pendingByReqId: Record<string, "approve" | "reject">;
  errorByReqId: Record<string, string>;
}

export function createApprovalInboxDraft(): ApprovalInboxDraft {
  return { noteByReqId: {}, pendingByReqId: {}, errorByReqId: {} };
}

export function renderApprovalInboxView(
  container: HTMLElement,
  store: MobileStore,
  draft: ApprovalInboxDraft = createApprovalInboxDraft(),
): void {
  const state = store.getState();
  const nodeNameById = new Map(
    state.snapshot.nodes.map((n) => [n.id, n.name]),
  );

  const totalCount = store.getPendingApprovalCount();

  const changeReqCards: string[] = [];
  const untrustedCards: string[] = [];
  const askpassCards: string[] = [];

  for (const bundle of state.approvals) {
    const nodeLabel = nodeNameById.get(bundle.node_id) ?? bundle.node_id;

    for (const req of bundle.change_requests as RemotePendingChangeRequest[]) {
      const noteVal = draft.noteByReqId[req.req_id] ?? "";
      const pending = draft.pendingByReqId[req.req_id];
      const disabledAttr = pending ? "disabled" : "";
      const decisionError = draft.errorByReqId[req.req_id];
      changeReqCards.push(`
        <article class="card" data-approval-req="${escapeHtml(req.req_id)}" data-node-id="${escapeHtml(bundle.node_id)}">
          <div class="row-between">
            <div>
              <strong>${escapeHtml(req.target_package_id)}</strong>
              <div class="muted mono">${escapeHtml(req.req_id)} · ${escapeHtml(formatTime(req.created_at_ms))}</div>
            </div>
            <span class="badge badge-accent">${escapeHtml(nodeLabel)}</span>
          </div>

          <p style="margin:8px 0">${escapeHtml(req.rationale)}</p>

          <div style="margin-bottom:8px">
            <span class="muted">Payload SHA-256:</span>
            <span class="mono" title="${escapeHtml(req.payload_sha256)}" data-role="payload-sha256">${escapeHtml(formatShortSha(req.payload_sha256 || "pending"))}</span>
          </div>

          <div style="margin-bottom:10px">
            ${renderPermissionDeltaPills(req.permission_delta)}
          </div>

          ${renderUnifiedDiff(req.diff_text)}

          <div style="margin-top:10px">
            <input
              type="text"
              class="input"
              data-approval-note="${escapeHtml(req.req_id)}"
              placeholder="Optional reviewer note…"
              value="${escapeHtml(noteVal)}"
            />
          </div>

          ${decisionError ? `<div class="error-banner" style="margin-top:10px" data-role="approval-error">${escapeHtml(decisionError)}</div>` : ""}

          <div class="row-between" style="margin-top:10px">
            <button
              type="button"
              class="btn btn-danger btn-sm"
              data-action="reject-change"
              data-node-id="${escapeHtml(bundle.node_id)}"
              data-req-id="${escapeHtml(req.req_id)}"
              data-sha256="${escapeHtml(req.payload_sha256)}"
              ${disabledAttr}
            >
              ${pending === "reject" ? "Rejecting…" : "Reject"}
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              data-action="approve-change"
              data-node-id="${escapeHtml(bundle.node_id)}"
              data-req-id="${escapeHtml(req.req_id)}"
              data-sha256="${escapeHtml(req.payload_sha256)}"
              ${disabledAttr}
            >
              ${pending === "approve" ? "Approving…" : "Approve (FaceID / Biometric)"}
            </button>
          </div>
        </article>
      `);
    }

    for (const cfg of bundle.untrusted_configs) {
      untrustedCards.push(`
        <article class="card card-warning" data-untrusted-config="${escapeHtml(cfg.config_path)}">
          <div class="row-between">
            <strong>Untrusted ${escapeHtml(cfg.kind)}</strong>
            <span class="badge badge-accent">${escapeHtml(nodeLabel)}</span>
          </div>
          <div class="mono" style="margin-top:6px;word-break:break-all">${escapeHtml(cfg.config_path)}</div>
          <div class="muted mono" style="margin-top:4px;word-break:break-all">SHA-256: ${escapeHtml(cfg.sha256_hex)}</div>
        </article>
      `);
    }

    for (const prompt of bundle.askpass_prompts) {
      askpassCards.push(`
        <article class="card card-warning" data-askpass-prompt="${escapeHtml(prompt.prompt_id)}">
          <div class="row-between">
            <strong>SUDO_ASKPASS Prompt</strong>
            <span class="badge badge-accent">${escapeHtml(nodeLabel)}</span>
          </div>
          <div class="mono" style="margin-top:6px">${escapeHtml(prompt.command_summary)}</div>
          <div class="muted" style="margin-top:4px">${escapeHtml(formatTime(prompt.created_at_ms))}</div>
        </article>
      `);
    }
  }

  markView(container, "approvals");
  const rerender = (): void =>
    rerenderIfShown(container, "approvals", () =>
      renderApprovalInboxView(container, store, draft),
    );

  container.innerHTML = `
    <div class="row-between" style="margin-bottom:10px">
      <div>
        <h2 style="margin:0;font-size:18px">Approval Inbox</h2>
        <div class="muted">${totalCount} pending ${totalCount === 1 ? "item" : "items"}</div>
      </div>
      <button type="button" class="btn btn-sm" data-action="refresh-approvals">Refresh</button>
    </div>

    ${
      totalCount === 0
        ? `<div class="card" data-role="approvals-empty"><p class="muted" style="margin:0">All caught up — no pending signed change requests, untrusted configs, or askpass prompts.</p></div>`
        : `${changeReqCards.join("")}${untrustedCards.join("")}${askpassCards.join("")}`
    }
  `;

  container.querySelector('[data-action="refresh-approvals"]')?.addEventListener("click", async () => {
    await store.refreshApprovals();
  });

  container.querySelectorAll<HTMLInputElement>("[data-approval-note]").forEach((input) => {
    input.addEventListener("input", () => {
      const reqId = input.dataset.approvalNote;
      if (reqId) {
        draft.noteByReqId[reqId] = input.value;
      }
    });
  });

  const handleDecision = async (btn: HTMLButtonElement, approved: boolean): Promise<void> => {
    const nodeId = btn.dataset.nodeId;
    const reqId = btn.dataset.reqId;
    const payloadSha256 = btn.dataset.sha256 ?? "";
    if (!nodeId || !reqId || draft.pendingByReqId[reqId]) {
      return;
    }
    const note = draft.noteByReqId[reqId]?.trim() || null;
    draft.pendingByReqId[reqId] = approved ? "approve" : "reject";
    delete draft.errorByReqId[reqId];
    rerender();
    try {
      await store.submitSignedApproval({
        nodeId,
        reqId,
        payloadSha256,
        approved,
        note,
      });
      delete draft.noteByReqId[reqId];
    } catch (err) {
      // The card and its note stay; the reason shows on the card.
      draft.errorByReqId[reqId] = errorText(err);
    } finally {
      delete draft.pendingByReqId[reqId];
      rerender();
    }
  };

  container.querySelectorAll<HTMLButtonElement>('[data-action="approve-change"]').forEach((btn) => {
    btn.addEventListener("click", () => handleDecision(btn, true));
  });

  container.querySelectorAll<HTMLButtonElement>('[data-action="reject-change"]').forEach((btn) => {
    btn.addEventListener("click", () => handleDecision(btn, false));
  });
}
