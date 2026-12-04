import { getDefaultSkinClient, type SkinSdkClient } from "./ipc.js";
import { getDefaultWorldStore, type WorldStore } from "./world-store.js";

export const SHARED_COMPONENT_CSS = `
:host {
  display: block;
  box-sizing: border-box;
  font-family: var(--bs-font-sans, -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif);
  color: var(--bs-text, #eceff4);
  font-size: 13px;
  line-height: 1.45;
  -webkit-font-smoothing: antialiased;
}
*, *::before, *::after {
  box-sizing: border-box;
}
/* Lucide icons from icon(): 1em square, in the color of the text. */
.bs-icon {
  flex: none;
  width: 1em;
  height: 1em;
  vertical-align: -0.125em;
}
/* A button with an icon before its label. */
.bs-with-icon {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.bs-root {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.bs-panel {
  background: var(--bs-panel-bg, var(--bs-surface, #1a1e28));
  border: var(--bs-panel-border, 1px solid var(--bs-border, rgba(255, 255, 255, 0.07)));
  border-radius: var(--bs-panel-radius, var(--bs-radius, 8px));
  padding: var(--bs-panel-padding, 12px);
}
.bs-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 10px;
}
.bs-title {
  font-weight: 600;
  font-size: 14px;
  margin: 0;
}
.bs-muted {
  color: var(--bs-text-muted, #98a2b3);
  font-size: 12px;
}
.bs-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
.bs-col {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.bs-btn {
  appearance: none;
  background: var(--bs-surface-elevated, #1f2430);
  color: var(--bs-text, #eef1f7);
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  padding: 5px 10px;
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
}
.bs-btn:hover:not(:disabled) {
  border-color: var(--bs-accent, #5b8cff);
}
.bs-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.bs-btn-primary {
  background: var(--bs-accent, #5b8cff);
  border-color: var(--bs-accent, #5b8cff);
  color: #fff;
}
.bs-btn-danger {
  background: var(--bs-danger, #f05a5a);
  border-color: var(--bs-danger, #f05a5a);
  color: #fff;
}
.bs-btn-success {
  background: var(--bs-success, #3ecf8e);
  border-color: var(--bs-success, #3ecf8e);
  color: #091310;
  font-weight: 600;
}
.bs-input, .bs-select, .bs-textarea {
  width: 100%;
  background: var(--bs-bg, #0f1117);
  color: var(--bs-text, #eef1f7);
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  padding: 6px 8px;
  font-size: 12px;
  font-family: inherit;
}
.bs-textarea {
  font-family: var(--bs-font-mono, ui-monospace, monospace);
  min-height: 72px;
  resize: vertical;
}
.bs-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 500;
  background: var(--bs-surface-elevated, #1f2430);
  border: 1px solid var(--bs-border, #2c3344);
}
.bs-dot {
  width: 8px;
  height: 8px;
  border-radius: 999px;
  display: inline-block;
  flex-shrink: 0;
}
.bs-dot-idle { background: var(--bs-text-muted, #98a2b3); }
.bs-dot-working, .bs-dot-acting, .bs-dot-thinking, .bs-dot-running { background: var(--bs-accent, #5b8cff); }
.bs-dot-completed, .bs-dot-online { background: var(--bs-success, #3ecf8e); }
.bs-dot-needs_input, .bs-dot-waiting_input, .bs-dot-paused, .bs-dot-pending_config_trust { background: var(--bs-warning, #f5a623); }
.bs-dot-error, .bs-dot-failed, .bs-dot-cancelled { background: var(--bs-danger, #f05a5a); }
.bs-banner {
  padding: 8px 10px;
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  border: 1px solid var(--bs-warning, #f5a623);
  background: rgba(245, 166, 35, 0.12);
  font-size: 12px;
}
.bs-error {
  padding: 8px 10px;
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  border: 1px solid var(--bs-danger, #f05a5a);
  background: rgba(240, 90, 90, 0.12);
  color: var(--bs-danger, #f05a5a);
  font-size: 12px;
}
.bs-md-p { margin: 0 0 6px 0; }
.bs-md-p:last-child { margin-bottom: 0; }
.bs-md-pre {
  background: var(--bs-bg, #0f1117);
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: 6px;
  padding: 8px;
  overflow-x: auto;
  font-family: var(--bs-font-mono, ui-monospace, monospace);
  font-size: 12px;
  margin: 6px 0;
}
.bs-md-inline-code {
  background: var(--bs-bg, #0f1117);
  padding: 1px 4px;
  border-radius: 4px;
  font-family: var(--bs-font-mono, ui-monospace, monospace);
  font-size: 11px;
}
.bs-md-ul, .bs-md-ol { margin: 4px 0; padding-left: 18px; }
.bs-md-h { margin: 8px 0 4px; font-weight: 600; line-height: 1.3; }
h1.bs-md-h { font-size: 1.3em; }
h2.bs-md-h { font-size: 1.18em; }
h3.bs-md-h { font-size: 1.08em; }
h4.bs-md-h, h5.bs-md-h, h6.bs-md-h { font-size: 1em; }
.bs-md-h:first-child { margin-top: 0; }
.bs-md-table {
  border-collapse: collapse;
  margin: 6px 0;
  font-size: 0.95em;
  display: block;
  max-width: 100%;
  overflow-x: auto;
}
.bs-md-table th, .bs-md-table td {
  border: 1px solid var(--bs-border, #2c3344);
  padding: 4px 8px;
  text-align: left;
  vertical-align: top;
}
.bs-md-table th { font-weight: 600; background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.04); }
/* Keyboard focus is always visible (review-3 U22). */
:focus-visible {
  outline: 2px solid var(--bs-accent, #5e8bff);
  outline-offset: 2px;
}
/* No motion for users who ask for less (review-3 U22). */
@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after {
    transition-duration: 0.01ms !important;
    animation-duration: 0.01ms !important;
    animation-iteration-count: 1 !important;
    scroll-behavior: auto !important;
  }
}
`;

/** Base class for all `@bot-swarm/skin-sdk` Shadow DOM custom elements. */
export abstract class BsElement extends HTMLElement {
  protected readonly root: ShadowRoot;
  protected readonly bodyEl: HTMLDivElement;
  private _store?: WorldStore;
  private _client?: SkinSdkClient;
  private unsubStore?: () => void;

  constructor(extraCss = "") {
    super();
    this.root = this.attachShadow({ mode: "open" });
    const style = document.createElement("style");
    style.textContent = SHARED_COMPONENT_CSS + "\n" + extraCss;
    this.root.appendChild(style);
    this.bodyEl = document.createElement("div");
    this.bodyEl.className = "bs-root";
    this.root.appendChild(this.bodyEl);
  }

  get store(): WorldStore {
    return this._store ?? getDefaultWorldStore();
  }

  set store(value: WorldStore) {
    this._store = value;
    this.rebindStore();
    this.render();
  }

  get client(): SkinSdkClient {
    return this._client ?? getDefaultSkinClient();
  }

  set client(value: SkinSdkClient) {
    this._client = value;
  }

  connectedCallback(): void {
    this.rebindStore();
    this.onConnect();
    this.render();
  }

  disconnectedCallback(): void {
    this.unsubStore?.();
    this.unsubStore = undefined;
    this.onDisconnect();
  }

  private rebindStore(): void {
    this.unsubStore?.();
    this.unsubStore = undefined;
    if (this.isConnected) {
      this.unsubStore = this.store.subscribe(() => {
        this.onStoreUpdate();
      });
    }
  }

  protected onConnect(): void {}
  protected onDisconnect(): void {}
  protected onStoreUpdate(): void {
    this.render();
  }

  protected emitEvent<T>(name: string, detail: T): void {
    this.dispatchEvent(
      new CustomEvent<T>(name, {
        detail,
        bubbles: true,
        composed: true,
      }),
    );
  }

  protected abstract render(): void;
}
