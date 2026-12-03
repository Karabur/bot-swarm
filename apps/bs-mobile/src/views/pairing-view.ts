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

/**
 * Finds the first `bspair://` URI in pasted text, so a whole terminal line such as
 * `URI: bspair://...` (from `bot-swarm-daemon pair --role admin-client`) also works.
 */
export function extractBsPairUri(text: string): string | null {
  const match = /bspair:\/\/[^\s"'<>`]+/i.exec(text);
  if (!match) {
    return null;
  }
  return match[0].replace(/[.,;:)\]]+$/, "");
}

type BarcodeDetectorCtor = new (opts: { formats: string[] }) => {
  detect(source: unknown): Promise<Array<{ rawValue?: string }>>;
};

/** What the camera QR scanner needs. WKWebView (iOS) has no `BarcodeDetector`. */
export interface QrScanDeps {
  BarcodeDetector?: BarcodeDetectorCtor;
  getUserMedia?: (constraints: MediaStreamConstraints) => Promise<MediaStream>;
}

export function defaultQrScanDeps(): QrScanDeps {
  const win = window as unknown as { BarcodeDetector?: BarcodeDetectorCtor };
  const media = typeof navigator !== "undefined" ? navigator.mediaDevices : undefined;
  return {
    BarcodeDetector: win.BarcodeDetector,
    getUserMedia: media?.getUserMedia ? (c) => media.getUserMedia(c) : undefined,
  };
}

export function qrScanSupported(deps: QrScanDeps = defaultQrScanDeps()): boolean {
  return Boolean(deps.BarcodeDetector && deps.getUserMedia);
}

/** Reads the clipboard if the WebView allows it (Safari asks the user on a tap). */
export function clipboardReadSupported(): boolean {
  return typeof navigator !== "undefined" && typeof navigator.clipboard?.readText === "function";
}

/**
 * Opens the rear camera and looks for a `bspair://` QR code in successive frames until one is
 * found or `timeoutMs` passes. The camera is always released.
 */
export async function scanForBsPairUri(
  deps: QrScanDeps,
  opts: { timeoutMs?: number; intervalMs?: number } = {},
): Promise<string | null> {
  if (!deps.BarcodeDetector || !deps.getUserMedia) {
    throw new Error("Camera QR scanning is not available on this device.");
  }
  const timeoutMs = opts.timeoutMs ?? 15_000;
  const intervalMs = opts.intervalMs ?? 250;
  const stream = await deps.getUserMedia({ video: { facingMode: "environment" } });
  try {
    const video = document.createElement("video");
    video.muted = true;
    video.setAttribute("playsinline", "");
    video.srcObject = stream;
    try {
      await video.play();
    } catch {
      // Some WebViews refuse autoplay of a hidden element; frames may still decode.
    }
    const detector = new deps.BarcodeDetector({ formats: ["qr_code"] });
    const deadline = Date.now() + timeoutMs;
    do {
      const codes = await detector.detect(video);
      for (const code of codes) {
        const uri = code.rawValue ? extractBsPairUri(code.rawValue) : null;
        if (uri) {
          return uri;
        }
      }
      await new Promise((resolve) => setTimeout(resolve, intervalMs));
    } while (Date.now() < deadline);
    return null;
  } finally {
    for (const track of stream.getTracks()) {
      track.stop();
    }
  }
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
  scanDeps: QrScanDeps = defaultQrScanDeps(),
): void {
  const canScan = qrScanSupported(scanDeps);
  const canReadClipboard = clipboardReadSupported();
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
          Run <span class="mono">bot-swarm-daemon pair --role admin-client</span> on the node, then ${canScan ? "scan its QR code or " : ""}paste the <span class="mono">bspair://</span> URI it prints.
        </p>
        ${
          canScan
            ? ""
            : `<div class="status-banner" data-role="pair-paste-hint">This device cannot scan QR codes in the app. Copy the <span class="mono">bspair://</span> URI line from the terminal and paste it below.</div>`
        }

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
            <div class="row">
              ${canScan ? `<button type="button" class="btn" data-action="scan-qr">Scan QR Code</button>` : ""}
              ${canReadClipboard ? `<button type="button" class="btn" data-action="paste-uri">Paste</button>` : ""}
            </div>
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
    draft.uriInput = extractBsPairUri(input.value) ?? input.value;
    draft.submitError = null;
    renderPairingView(container, store, draft, scanDeps);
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

  container.querySelector('[data-action="paste-uri"]')?.addEventListener("click", async () => {
    try {
      const text = await navigator.clipboard.readText();
      const uri = extractBsPairUri(text);
      if (uri) {
        draft.uriInput = uri;
        draft.qrMessage = "Pasted bspair:// URI from the clipboard.";
      } else {
        draft.qrMessage = "The clipboard does not hold a bspair:// URI.";
      }
    } catch (err) {
      draft.qrMessage = `Cannot read the clipboard: ${err instanceof Error ? err.message : String(err)}. Paste into the field instead.`;
    }
    renderPairingView(container, store, draft, scanDeps);
  });

  container.querySelector('[data-action="scan-qr"]')?.addEventListener("click", async () => {
    draft.qrMessage = "Point the camera at the QR code…";
    renderPairingView(container, store, draft, scanDeps);
    try {
      const detected = await scanForBsPairUri(scanDeps);
      if (detected) {
        draft.uriInput = detected;
        draft.qrMessage = "Detected bspair:// QR ticket.";
      } else {
        draft.qrMessage = "No bspair:// QR code found. Try again or paste the URI.";
      }
    } catch (err) {
      draft.qrMessage = `QR scan failed: ${err instanceof Error ? err.message : String(err)}. Paste the URI instead.`;
    }
    renderPairingView(container, store, draft, scanDeps);
  });

  container.querySelector('[data-form="pair-node"]')?.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const check = parseBsPairUri(draft.uriInput);
    if (!check.ok) {
      draft.submitError = check.error;
      renderPairingView(container, store, draft, scanDeps);
      return;
    }

    draft.submitting = true;
    draft.submitError = null;
    renderPairingView(container, store, draft, scanDeps);

    try {
      await store.pairNode(check.value.raw);
      draft.uriInput = "";
      draft.submitting = false;
    } catch (err) {
      draft.submitting = false;
      draft.submitError = err instanceof Error ? err.message : String(err);
      renderPairingView(container, store, draft, scanDeps);
    }
  });
}
