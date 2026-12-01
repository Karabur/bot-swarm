import { escapeHtml, type MobileStore } from "../state.js";

export interface ParsedBsPairUri {
  raw: string;
  host: string;
  port: number;
  fingerprint: string | null;
  tokenPreview: string | null;
  expiresAtMs: number | null;
}

export type BsPairParseResult =
  | { ok: true; value: ParsedBsPairUri }
  | { ok: false; error: string };

/**
 * Validates and parses a `bspair://<host>:<port>?fp=...&secret=...&exp=...` pairing ticket.
 */
export function parseBsPairUri(rawInput: string): BsPairParseResult {
  const raw = rawInput.trim();
  if (!raw) {
    return { ok: false, error: "Enter a bspair:// URI or scan a QR code." };
  }
  if (!raw.toLowerCase().startsWith("bspair://")) {
    return {
      ok: false,
      error: "Invalid scheme: expected a bspair:// pairing URI.",
    };
  }

  let parsed: URL;
  try {
    parsed = new URL(raw);
  } catch {
    return { ok: false, error: "Malformed bspair:// URI." };
  }

  if (parsed.protocol !== "bspair:") {
    return {
      ok: false,
      error: `Expected bspair:// scheme, got ${parsed.protocol}`,
    };
  }

  const host = parsed.hostname.replace(/^\[|\]$/g, "").trim();
  if (!host) {
    return { ok: false, error: "Missing host in bspair:// URI." };
  }

  const portNum = Number(parsed.port);
  if (!parsed.port || !Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
    return { ok: false, error: "Missing or invalid port in bspair:// URI." };
  }

  const fp =
    parsed.searchParams.get("fp")?.trim() ||
    parsed.searchParams.get("fingerprint")?.trim() ||
    null;
  const secret =
    parsed.searchParams.get("secret")?.trim() ||
    parsed.searchParams.get("token")?.trim() ||
    null;

  if (!fp && !secret) {
    return {
      ok: false,
      error: "Pairing URI must include a certificate fingerprint (fp) or pairing secret.",
    };
  }

  const expRaw = parsed.searchParams.get("exp")?.trim();
  let expiresAtMs: number | null = null;
  if (expRaw) {
    const num = Number(expRaw);
    if (!Number.isFinite(num)) {
      return { ok: false, error: "Invalid expiration timestamp (exp)." };
    }
    expiresAtMs = num;
  }

  const tokenPreview = secret
    ? secret.length > 8
      ? `${secret.slice(0, 4)}…${secret.slice(-4)}`
      : "••••"
    : null;

  return {
    ok: true,
    value: {
      raw,
      host,
      port: portNum,
      fingerprint: fp ? fp.toLowerCase() : null,
      tokenPreview,
      expiresAtMs,
    },
  };
}

export interface PairingDraftState {
  uriInput: string;
  qrMessage: string | null;
  submitError: string | null;
  submitting: boolean;
}

export function createPairingDraft(): PairingDraftState {
  return {
    uriInput: "",
    qrMessage: null,
    submitError: null,
    submitting: false,
  };
}

export function renderPairingView(
  container: HTMLElement,
  store: MobileStore,
  draft: PairingDraftState = createPairingDraft(),
): void {
  const parsed = draft.uriInput.trim() ? parseBsPairUri(draft.uriInput) : null;

  let previewHtml = "";
  if (parsed && parsed.ok) {
    const v = parsed.value;
    previewHtml = `
      <div class="card" data-role="pair-preview">
        <div class="row-between">
          <strong>Pairing Ticket Preview</strong>
          <span class="badge badge-online">Valid URI</span>
        </div>
        <div class="stack" style="margin-top:8px">
          <div><span class="muted">Endpoint:</span> <span class="mono">${escapeHtml(v.host)}:${escapeHtml(v.port)}</span></div>
          ${v.fingerprint ? `<div><span class="muted">Cert SHA-256:</span> <span class="mono">${escapeHtml(v.fingerprint)}</span></div>` : ""}
          ${v.tokenPreview ? `<div><span class="muted">Pairing Token:</span> <span class="mono">${escapeHtml(v.tokenPreview)}</span></div>` : ""}
          ${v.expiresAtMs !== null ? `<div><span class="muted">Expires:</span> <span class="mono">${escapeHtml(new Date(v.expiresAtMs).toISOString())}</span></div>` : ""}
        </div>
      </div>
    `;
  } else if (parsed && !parsed.ok) {
    previewHtml = `<div class="error-banner" data-role="pair-validation-error">${escapeHtml(parsed.error)}</div>`;
  }

  container.innerHTML = `
    <div class="sheet-backdrop" data-modal="pairing">
      <div class="sheet-panel" role="dialog" aria-label="Pair Swarm Node">
        <div class="row-between" style="margin-bottom:12px">
          <h2 style="margin:0;font-size:18px">Pair Swarm Node</h2>
          <button type="button" class="btn btn-sm" data-action="close-pairing">Close</button>
        </div>
        <p class="muted" style="margin-top:0">
          Scan the QR code shown by <span class="mono">bs-desktop</span> or <span class="mono">bs-headless</span>, or paste a <span class="mono">bspair://</span> URI.
        </p>

        ${draft.submitError ? `<div class="error-banner" data-role="pair-submit-error">${escapeHtml(draft.submitError)}</div>` : ""}
        ${draft.qrMessage ? `<div class="status-banner" data-role="pair-qr-status">${escapeHtml(draft.qrMessage)}</div>` : ""}

        <form data-form="pair-node" class="stack">
          <div>
            <label class="field-label" for="pair-uri-input">Pairing URI</label>
            <input
              id="pair-uri-input"
              class="input mono"
              type="text"
              data-role="pair-uri-input"
              placeholder="bspair://100.64.0.2:7443?fp=...&secret=...&exp=..."
              value="${escapeHtml(draft.uriInput)}"
            />
          </div>

          ${previewHtml}

          <div class="row" style="justify-content:space-between">
            <button type="button" class="btn" data-action="scan-qr">Scan QR Code</button>
            <button
              type="submit"
              class="btn btn-primary"
              data-action="submit-pair"
              ${!parsed || !parsed.ok || draft.submitting ? "disabled" : ""}
            >
              ${draft.submitting ? "Pairing…" : "Pair Node"}
            </button>
          </div>
        </form>
      </div>
    </div>
  `;

  const input = container.querySelector<HTMLInputElement>('[data-role="pair-uri-input"]');
  input?.addEventListener("input", () => {
    draft.uriInput = input.value;
    draft.submitError = null;
    renderPairingView(container, store, draft);
    const nextInput = container.querySelector<HTMLInputElement>('[data-role="pair-uri-input"]');
    if (nextInput) {
      nextInput.focus();
      const len = nextInput.value.length;
      nextInput.setSelectionRange(len, len);
    }
  });

  container.querySelector('[data-action="close-pairing"]')?.addEventListener("click", () => {
    store.openModal(null);
  });

  container.querySelector('[data-action="scan-qr"]')?.addEventListener("click", async () => {
    const win = window as unknown as {
      BarcodeDetector?: new (opts: { formats: string[] }) => {
        detect(source: unknown): Promise<Array<{ rawValue?: string }>>;
      };
    };
    if (!win.BarcodeDetector || !navigator.mediaDevices?.getUserMedia) {
      draft.qrMessage =
        "Camera QR scanner is unavailable in this environment. Paste the bspair:// URI above instead.";
      renderPairingView(container, store, draft);
      return;
    }

    try {
      const stream = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: "environment" },
      });
      const video = document.createElement("video");
      video.srcObject = stream;
      await video.play();
      const detector = new win.BarcodeDetector({ formats: ["qr_code"] });
      const codes = await detector.detect(video);
      for (const track of stream.getTracks()) {
        track.stop();
      }
      const detected = codes.find((c) => c.rawValue?.startsWith("bspair://"))?.rawValue;
      if (detected) {
        draft.uriInput = detected;
        draft.qrMessage = "Detected bspair:// QR ticket.";
      } else {
        draft.qrMessage = "No bspair:// QR code detected in frame. Try again or paste URI.";
      }
    } catch (err) {
      draft.qrMessage = `QR scan failed: ${err instanceof Error ? err.message : String(err)}`;
    }
    renderPairingView(container, store, draft);
  });

  container.querySelector('[data-form="pair-node"]')?.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const check = parseBsPairUri(draft.uriInput);
    if (!check.ok) {
      draft.submitError = check.error;
      renderPairingView(container, store, draft);
      return;
    }

    draft.submitting = true;
    draft.submitError = null;
    renderPairingView(container, store, draft);

    try {
      await store.pairNode(check.value.raw);
      draft.uriInput = "";
      draft.submitting = false;
    } catch (err) {
      draft.submitting = false;
      draft.submitError = err instanceof Error ? err.message : String(err);
      renderPairingView(container, store, draft);
    }
  });
}
