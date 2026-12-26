import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ClipboardEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { BrowserLiveTab, BrowserTakeoverInput } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { errorMessage } from "../../utils/errors.js";
import {
  useBrowserLiveConnection,
  useBrowserLiveState,
  useBrowserMinimizedDockSlot,
} from "./browser-live-store.js";
import "./BrowserLiveOverlay.css";

function displayHost(url: string, title: string): string {
  if (url && url !== "about:blank") {
    try {
      const parsed = new URL(url);
      if (parsed.hostname) return parsed.hostname;
    } catch {
      // Fall through to title/url display.
    }
  }
  if (title.trim()) return title.trim();
  return url && url !== "about:blank" ? url : "Browser";
}

function mouseButton(btn: number): "left" | "middle" | "right" {
  return btn === 2 ? "right" : btn === 1 ? "middle" : "left";
}

function keyModifiers(ev: ReactKeyboardEvent<HTMLImageElement>): number {
  return (
    (ev.altKey ? 1 : 0) |
    (ev.ctrlKey ? 2 : 0) |
    (ev.metaKey ? 4 : 0) |
    (ev.shiftKey ? 8 : 0)
  );
}

function tabControlState(tab: BrowserLiveTab): "user" | "pending" | "bot" {
  if (tab.takeover_status === "pending") return "pending";
  return tab.control === "user" ? "user" : "bot";
}

function BrowserMinimizedButton({
  tab,
  onRestore,
}: {
  tab: BrowserLiveTab;
  onRestore: () => void;
}): ReactNode {
  const suspended = Boolean(tab.suspended);
  const control = tabControlState(tab);
  const hostLabel = displayHost(tab.url, tab.title);
  const label = suspended
    ? `Browser paused (session saved · ${hostLabel}) — click to resume`
    : control === "user"
      ? `Restore browser preview (you have control · ${hostLabel})`
      : control === "pending"
        ? `Restore browser preview (control requested · ${hostLabel})`
        : `Restore browser preview (${hostLabel})`;
  return (
    <button
      type="button"
      className="bs-browser-minimized-btn"
      data-testid="browser-live-minimized"
      data-action="restore-browser"
      data-control={control}
      data-suspended={suspended ? "true" : "false"}
      title={label}
      aria-label={label}
      onClick={onRestore}
    >
      <span className="bs-browser-minimized-ring" aria-hidden="true" />
      <Icon name="globe" className="bs-icon bs-browser-minimized-icon" />
    </button>
  );
}

/**
 * Inline slot placed above the chat input on the right. When the live browser preview is
 * minimized (manually or automatically after the Bot finishes browsing), renders only a compact
 * browser icon in normal flow (not floating, with no preview stream): animated and colored while
 * actively browsing, or grayed out when suspended with saved session state. Clicking restores
 * (or resumes) the browser preview.
 */
export function BrowserMinimizedDock(): ReactNode {
  const { store, state } = useBrowserLiveState();
  useBrowserMinimizedDockSlot(store);
  if (state.viewMode !== "minimized") return null;
  const activeTab =
    state.tabs.find((t) => t.tab_id === state.selectedTabId) ?? state.tabs[0] ?? null;
  if (!activeTab) return null;
  return (
    <div className="bs-browser-dock" data-testid="browser-live-minimized-dock">
      <BrowserMinimizedButton tab={activeTab} onRestore={() => store.restoreByUser()} />
    </div>
  );
}

/**
 * In-window live browser render stream.
 *
 * When a sandboxed browser starts, renders a compact live preview in the bottom-right corner
 * of the main window with minimize and expand controls. Minimizing stops the preview stream
 * and moves an animated colored browser icon inline above the chat input on the right;
 * expanding opens a centered popup taking ~70% of the main window (never a separate OS window).
 * Both stream views provide "Take control" (or "Hand back" while controlling) and "Stop" controls.
 */
export function BrowserLiveOverlay(): ReactNode {
  const client = useSkinClient();
  const { store, state } = useBrowserLiveState();
  useBrowserLiveConnection(store);

  const { tabs, selectedTabId, framesByTab, viewMode, dockCount } = state;
  const expanded = viewMode === "expanded";
  const [busy, setBusy] = useState<"control" | "stop" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [urlDraft, setUrlDraft] = useState("");
  const [urlFocused, setUrlFocused] = useState(false);
  const [userNote, setUserNote] = useState("");

  const viewportRef = useRef<HTMLImageElement>(null);
  const lastMouseMoveAt = useRef(0);

  const activeTab = tabs.find((t) => t.tab_id === selectedTabId) ?? tabs[0] ?? null;
  const activeFrame = activeTab ? framesByTab[activeTab.tab_id] ?? null : null;
  const isUserControl =
    activeTab !== null &&
    activeTab.control === "user" &&
    activeTab.takeover_status !== "pending";
  const isPendingTakeover = activeTab?.takeover_status === "pending";
  const liveUrl = activeFrame?.url || activeTab?.url || "";
  const liveTitle = activeFrame?.title || activeTab?.title || "";
  const frameWidth = activeFrame?.width || 1280;
  const frameHeight = activeFrame?.height || 800;

  useEffect(() => {
    if (!activeTab) {
      setError(null);
      setUserNote("");
    }
  }, [activeTab]);

  useEffect(() => {
    if (!urlFocused) {
      setUrlDraft(liveUrl);
    }
  }, [liveUrl, urlFocused]);

  // Focus the interactive viewport when user takes control in the expanded popup.
  useEffect(() => {
    if (expanded && isUserControl) {
      viewportRef.current?.focus();
    }
  }, [expanded, isUserControl]);

  // Escape collapses the popup unless the user is typing directly into the controlled browser.
  useEffect(() => {
    if (!expanded) return;
    const onKeyDown = (ev: KeyboardEvent): void => {
      if (ev.key !== "Escape") return;
      if (isUserControl && document.activeElement === viewportRef.current) return;
      store.collapseToMini();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [expanded, isUserControl, store]);

  const sendInput = useCallback(
    (input: BrowserTakeoverInput): void => {
      if (!activeTab || !isUserControl) return;
      void client
        .browser_live_input({ tab_id: activeTab.tab_id, input })
        .catch((err) => setError(errorMessage(err)));
    },
    [activeTab, client, isUserControl],
  );

  // Attach a non-passive wheel listener to the interactive viewport so scrolling doesn't scroll
  // the host page behind the popup.
  useEffect(() => {
    const img = viewportRef.current;
    if (!expanded || !isUserControl || !img) return;
    const onWheel = (ev: WheelEvent): void => {
      ev.preventDefault();
      const rect = img.getBoundingClientRect();
      const sx = rect.width > 0 ? frameWidth / rect.width : 1;
      const sy = rect.height > 0 ? frameHeight / rect.height : 1;
      sendInput({
        kind: "wheel",
        x: (ev.clientX - rect.left) * sx,
        y: (ev.clientY - rect.top) * sy,
        delta_x: ev.deltaX,
        delta_y: ev.deltaY,
      });
    };
    img.addEventListener("wheel", onWheel, { passive: false });
    return () => img.removeEventListener("wheel", onWheel);
  }, [expanded, frameHeight, frameWidth, isUserControl, sendInput]);

  if (!activeTab) return null;

  if (viewMode === "minimized") {
    // When an inline composer dock is mounted, it renders the icon above the input instead.
    if (dockCount > 0) return null;
    return (
      <aside
        className="bs-root bs-browser-minimized-fallback"
        aria-label="Minimized browser"
        data-testid="browser-live-minimized-fallback"
      >
        <BrowserMinimizedButton tab={activeTab} onRestore={() => store.restoreByUser()} />
      </aside>
    );
  }

  const coords = (ev: MouseEvent<HTMLImageElement>): { x: number; y: number } => {
    const img = viewportRef.current;
    if (!img) return { x: 0, y: 0 };
    const rect = img.getBoundingClientRect();
    const sx = rect.width > 0 ? frameWidth / rect.width : 1;
    const sy = rect.height > 0 ? frameHeight / rect.height : 1;
    return {
      x: (ev.clientX - rect.left) * sx,
      y: (ev.clientY - rect.top) * sy,
    };
  };

  const handleTakeControl = async (): Promise<void> => {
    setBusy("control");
    setError(null);
    store.expandByUser();
    try {
      const updated = await client.browser_live_take_control({ tab_id: activeTab.tab_id });
      if (updated) store.updateTab(updated);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(null);
    }
  };

  const handleReleaseControl = async (): Promise<void> => {
    setBusy("control");
    setError(null);
    try {
      const next = await client.browser_live_release_control({
        tab_id: activeTab.tab_id,
        cancelled: false,
        user_note: userNote.trim() || null,
      });
      setUserNote("");
      store.applyLiveState(next);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(null);
    }
  };

  const handleStop = async (): Promise<void> => {
    setBusy("stop");
    setError(null);
    try {
      const next = await client.browser_live_stop({ profile_id: activeTab.profile_id });
      store.applyLiveState(next);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(null);
    }
  };

  const handleUrlKeyDown = (ev: ReactKeyboardEvent<HTMLInputElement>): void => {
    if (ev.key !== "Enter") return;
    let target = urlDraft.trim();
    if (!target) return;
    if (!target.includes("://") && !target.startsWith("about:")) {
      target = `https://${target}`;
      setUrlDraft(target);
    }
    sendInput({ kind: "navigate", url: target });
  };

  const handleViewportMouseMove = (ev: MouseEvent<HTMLImageElement>): void => {
    if (!isUserControl) return;
    const now = performance.now();
    if (now - lastMouseMoveAt.current < 30) return;
    lastMouseMoveAt.current = now;
    const { x, y } = coords(ev);
    sendInput({ kind: "mouse_move", x, y });
  };

  const handleViewportMouseDown = (ev: MouseEvent<HTMLImageElement>): void => {
    if (!isUserControl) return;
    ev.preventDefault();
    viewportRef.current?.focus();
    const { x, y } = coords(ev);
    sendInput({ kind: "mouse_down", x, y, button: mouseButton(ev.button) });
  };

  const handleViewportMouseUp = (ev: MouseEvent<HTMLImageElement>): void => {
    if (!isUserControl) return;
    const { x, y } = coords(ev);
    sendInput({ kind: "mouse_up", x, y, button: mouseButton(ev.button) });
  };

  const handleViewportKeyDown = (ev: ReactKeyboardEvent<HTMLImageElement>): void => {
    if (!isUserControl) return;
    if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "v") return;
    ev.preventDefault();
    const text = ev.key.length === 1 && !ev.ctrlKey && !ev.metaKey ? ev.key : null;
    sendInput({
      kind: "key_down",
      key: ev.key,
      code: ev.code,
      text,
      modifiers: keyModifiers(ev),
    });
  };

  const handleViewportKeyUp = (ev: ReactKeyboardEvent<HTMLImageElement>): void => {
    if (!isUserControl) return;
    ev.preventDefault();
    sendInput({
      kind: "key_up",
      key: ev.key,
      code: ev.code,
      modifiers: keyModifiers(ev),
    });
  };

  const handleViewportPaste = (ev: ClipboardEvent<HTMLImageElement>): void => {
    if (!isUserControl) return;
    ev.preventDefault();
    const text = ev.clipboardData.getData("text/plain");
    if (text) sendInput({ kind: "insert_text", text });
  };

  const streamSrc = activeFrame ? `data:image/jpeg;base64,${activeFrame.jpeg_b64}` : null;
  const hostLabel = displayHost(liveUrl, liveTitle);
  const dotClass =
    isUserControl || isPendingTakeover ? "bs-dot bs-dot-needs_input" : "bs-dot bs-dot-working";

  if (!expanded) {
    return (
      <aside
        className="bs-root bs-browser-mini"
        aria-label="Browser live stream"
        data-testid="browser-live-mini"
        data-control={isUserControl ? "user" : "bot"}
      >
        <div
          className="bs-browser-mini-viewport"
          onClick={() => store.expandByUser()}
        >
          {streamSrc ? (
            <img
              className="bs-browser-mini-stream"
              src={streamSrc}
              alt="Sandboxed browser live stream"
              draggable={false}
            />
          ) : (
            <div className="bs-browser-placeholder">
              <Icon name="globe" />
              <span>Starting browser…</span>
            </div>
          )}
          <div className="bs-browser-mini-controls">
            <button
              type="button"
              className="bs-browser-mini-ctrl-btn"
              data-action="minimize-browser"
              title="Minimize browser preview"
              aria-label="Minimize browser preview"
              onClick={(ev) => {
                ev.stopPropagation();
                store.minimizeByUser();
              }}
            >
              <Icon name="minus" />
            </button>
            <button
              type="button"
              className="bs-browser-mini-ctrl-btn bs-browser-expand-btn"
              data-action="expand-browser"
              title="Expand browser view"
              aria-label="Expand browser view"
              onClick={(ev) => {
                ev.stopPropagation();
                store.expandByUser();
              }}
            >
              <Icon name="maximize-2" />
            </button>
          </div>
        </div>
        <div className="bs-browser-mini-bar">
          <div className="bs-browser-mini-meta" title={liveUrl || hostLabel}>
            <span className={dotClass} aria-hidden="true" />
            <span className="bs-browser-mini-host">{hostLabel}</span>
          </div>
          <div className="bs-browser-mini-actions">
            {isUserControl ? (
              <button
                type="button"
                className="bs-btn bs-btn-primary"
                data-action="release-control"
                disabled={busy !== null}
                onClick={() => void handleReleaseControl()}
              >
                Hand back
              </button>
            ) : (
              <button
                type="button"
                className="bs-btn bs-btn-primary"
                data-action="take-control"
                disabled={busy !== null}
                onClick={() => void handleTakeControl()}
              >
                Take control
              </button>
            )}
            <button
              type="button"
              className="bs-btn bs-btn-danger"
              data-action="stop-browser"
              disabled={busy !== null}
              onClick={() => void handleStop()}
            >
              Stop
            </button>
          </div>
        </div>
      </aside>
    );
  }

  return (
    <div className="bs-root bs-browser-popup-host">
      <div
        className="bs-browser-backdrop"
        data-testid="browser-live-backdrop"
        onClick={(ev) => {
          if (ev.target === ev.currentTarget) store.collapseToMini();
        }}
      >
        <section
          className="bs-browser-popup"
          role="dialog"
          aria-modal="true"
          aria-label="Browser live view"
          data-testid="browser-live-popup"
          data-control={isUserControl ? "user" : "bot"}
          tabIndex={-1}
        >
          <header className="bs-browser-popup-head">
            <div className="bs-browser-popup-nav">
              <span
                className="bs-browser-status-pill"
                data-state={isUserControl ? "user" : isPendingTakeover ? "pending" : "bot"}
              >
                <span className={dotClass} aria-hidden="true" />
                <span>
                  {isUserControl
                    ? "You have control"
                    : isPendingTakeover
                      ? "Control requested"
                      : "Bot browsing"}
                </span>
              </span>
              {isUserControl && (
                <>
                  <button
                    type="button"
                    className="bs-browser-icon-btn"
                    data-action="browser-back"
                    title="Back"
                    aria-label="Back"
                    onClick={() => sendInput({ kind: "back" })}
                  >
                    <Icon name="arrow-left" />
                  </button>
                  <button
                    type="button"
                    className="bs-browser-icon-btn"
                    data-action="browser-forward"
                    title="Forward"
                    aria-label="Forward"
                    onClick={() => sendInput({ kind: "forward" })}
                  >
                    <Icon name="arrow-right" />
                  </button>
                  <button
                    type="button"
                    className="bs-browser-icon-btn"
                    data-action="browser-reload"
                    title="Reload"
                    aria-label="Reload"
                    onClick={() => sendInput({ kind: "reload" })}
                  >
                    <Icon name="rotate-cw" />
                  </button>
                </>
              )}
              {isUserControl ? (
                <input
                  type="text"
                  className="bs-input bs-browser-url-input"
                  aria-label="Browser URL"
                  placeholder="https://…"
                  value={urlDraft}
                  onFocus={() => setUrlFocused(true)}
                  onBlur={() => setUrlFocused(false)}
                  onChange={(ev) => setUrlDraft(ev.target.value)}
                  onKeyDown={handleUrlKeyDown}
                />
              ) : (
                <span className="bs-browser-url-text" title={liveUrl || "about:blank"}>
                  {liveUrl || "about:blank"}
                </span>
              )}
            </div>
            <div className="bs-browser-popup-actions">
              {isUserControl ? (
                <button
                  type="button"
                  className="bs-btn bs-btn-primary bs-with-icon"
                  data-action="release-control"
                  disabled={busy !== null}
                  onClick={() => void handleReleaseControl()}
                >
                  <span>Hand back</span>
                </button>
              ) : (
                <button
                  type="button"
                  className="bs-btn bs-btn-primary bs-with-icon"
                  data-action="take-control"
                  disabled={busy !== null}
                  onClick={() => void handleTakeControl()}
                >
                  <Icon name="hand" />
                  <span>Take control</span>
                </button>
              )}
              <button
                type="button"
                className="bs-btn bs-btn-danger bs-with-icon"
                data-action="stop-browser"
                disabled={busy !== null}
                onClick={() => void handleStop()}
              >
                <Icon name="square" />
                <span>Stop</span>
              </button>
              <button
                type="button"
                className="bs-browser-icon-btn"
                data-action="minimize-browser"
                title="Minimize browser"
                aria-label="Minimize browser"
                onClick={() => store.minimizeByUser()}
              >
                <Icon name="minus" />
              </button>
              <button
                type="button"
                className="bs-browser-icon-btn"
                data-action="collapse-browser"
                title="Back to preview"
                aria-label="Back to preview"
                onClick={() => store.collapseToMini()}
              >
                <Icon name="minimize-2" />
              </button>
            </div>
          </header>

          {tabs.length > 1 && (
            <div className="bs-browser-tabs" role="tablist" aria-label="Open browser tabs">
              {tabs.map((tab) => (
                <button
                  key={tab.tab_id}
                  type="button"
                  role="tab"
                  className="bs-browser-tab"
                  aria-selected={tab.tab_id === activeTab.tab_id}
                  data-active={tab.tab_id === activeTab.tab_id}
                  onClick={() => store.selectTab(tab.tab_id)}
                >
                  {displayHost(tab.url, tab.title)}
                </button>
              ))}
            </div>
          )}

          {activeTab.takeover_reason && (
            <div className="bs-browser-banner" data-testid="browser-takeover-banner">
              <span className="bs-browser-banner-text">
                Bot asked: &ldquo;{activeTab.takeover_reason}&rdquo;
              </span>
              {isUserControl && activeTab.takeover_request_id && (
                <input
                  type="text"
                  className="bs-input bs-browser-note-input"
                  aria-label="Note for the Bot"
                  placeholder="Optional note for the Bot…"
                  value={userNote}
                  onChange={(ev) => setUserNote(ev.target.value)}
                />
              )}
            </div>
          )}

          {error && (
            <div className="bs-browser-error-bar">
              <div className="bs-error" role="alert">
                {error}
              </div>
            </div>
          )}

          <div className="bs-browser-stage">
            {streamSrc ? (
              <img
                ref={viewportRef}
                className="bs-browser-viewport"
                src={streamSrc}
                alt="Sandboxed browser live view"
                draggable={false}
                tabIndex={isUserControl ? 0 : -1}
                data-interactive={isUserControl}
                onMouseMove={handleViewportMouseMove}
                onMouseDown={handleViewportMouseDown}
                onMouseUp={handleViewportMouseUp}
                onKeyDown={handleViewportKeyDown}
                onKeyUp={handleViewportKeyUp}
                onPaste={handleViewportPaste}
              />
            ) : (
              <div className="bs-browser-placeholder">
                <Icon name="globe" />
                <span>Connecting to sandboxed browser…</span>
              </div>
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
