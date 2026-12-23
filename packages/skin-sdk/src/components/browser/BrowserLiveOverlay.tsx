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
import type {
  BrowserLiveFrame,
  BrowserLiveState,
  BrowserLiveTab,
  BrowserTakeoverInput,
} from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { errorMessage } from "../../utils/errors.js";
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

/**
 * In-window live browser render stream.
 *
 * When a sandboxed browser starts, renders a compact live preview in the bottom-right corner
 * of the main window. Hovering reveals an expand icon in the top-right corner of the stream;
 * expanding opens a centered popup taking ~70% of the main window (never a separate OS window).
 * Both views provide "Take control" (or "Hand back" while controlling) and "Stop" controls.
 */
export function BrowserLiveOverlay(): ReactNode {
  const client = useSkinClient();
  const [tabs, setTabs] = useState<BrowserLiveTab[]>([]);
  const [selectedTabId, setSelectedTabId] = useState<string | null>(null);
  const [framesByTab, setFramesByTab] = useState<Record<string, BrowserLiveFrame>>({});
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState<"control" | "stop" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [urlDraft, setUrlDraft] = useState("");
  const [urlFocused, setUrlFocused] = useState(false);
  const [userNote, setUserNote] = useState("");

  const viewportRef = useRef<HTMLImageElement>(null);
  const lastMouseMoveAt = useRef(0);

  const applyLiveState = useCallback((state: BrowserLiveState | undefined | null): void => {
    if (!state || !Array.isArray(state.tabs)) return;
    setTabs(state.tabs);
    if (state.tabs.length === 0) {
      setSelectedTabId(null);
      setExpanded(false);
      setFramesByTab({});
      setError(null);
      setUserNote("");
      return;
    }
    setSelectedTabId((prev) => {
      if (prev && state.tabs.some((t) => t.tab_id === prev)) return prev;
      return state.active_tab_id ?? state.tabs[0]?.tab_id ?? null;
    });
    setFramesByTab((prev) => {
      const activeIds = new Set(state.tabs.map((t) => t.tab_id));
      let changed = false;
      const next: Record<string, BrowserLiveFrame> = {};
      for (const [id, frame] of Object.entries(prev)) {
        if (activeIds.has(id)) next[id] = frame;
        else changed = true;
      }
      return changed ? next : prev;
    });
  }, []);

  const hydrate = useCallback(async (): Promise<void> => {
    try {
      const snap = await client.browser_live_state();
      if (!snap || !Array.isArray(snap.tabs)) return;
      applyLiveState({ tabs: snap.tabs, active_tab_id: snap.active_tab_id });
      if (snap.initial_frame) {
        const frame = snap.initial_frame;
        setFramesByTab((prev) => ({ ...prev, [frame.tab_id]: frame }));
      }
    } catch {
      // Ignore on hosts without browser support or during teardown.
    }
  }, [applyLiveState, client]);

  useEffect(() => {
    let active = true;
    const unsubs: Array<() => void> = [];

    const setup = async (): Promise<void> => {
      const [uState, uFrame, uExpand] = await Promise.all([
        client.onBrowserLiveState((state) => {
          if (active) applyLiveState(state);
        }),
        client.onBrowserLiveFrame((frame) => {
          if (!active || !frame?.tab_id || !frame.jpeg_b64) return;
          setFramesByTab((prev) => ({ ...prev, [frame.tab_id]: frame }));
          setTabs((prev) =>
            prev.map((t) =>
              t.tab_id === frame.tab_id
                ? {
                    ...t,
                    url: frame.url || t.url,
                    title: frame.title || t.title,
                  }
                : t,
            ),
          );
        }),
        client.onBrowserLiveExpand((ev) => {
          if (!active) return;
          if (ev?.tab_id) setSelectedTabId(ev.tab_id);
          setExpanded(true);
          void hydrate();
        }),
      ]);
      if (!active) {
        uState();
        uFrame();
        uExpand();
        return;
      }
      unsubs.push(uState, uFrame, uExpand);
      await hydrate();
    };

    void setup();
    return () => {
      active = false;
      for (const u of unsubs) u();
    };
  }, [applyLiveState, client, hydrate]);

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
      setExpanded(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [expanded, isUserControl]);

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
    setExpanded(true);
    try {
      const updated = await client.browser_live_take_control({ tab_id: activeTab.tab_id });
      if (updated) {
        setTabs((prev) => prev.map((t) => (t.tab_id === updated.tab_id ? updated : t)));
      }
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
      applyLiveState(next);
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
      applyLiveState(next);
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
          onClick={() => setExpanded(true)}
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
          <button
            type="button"
            className="bs-browser-expand-btn"
            data-action="expand-browser"
            title="Expand browser view"
            aria-label="Expand browser view"
            onClick={(ev) => {
              ev.stopPropagation();
              setExpanded(true);
            }}
          >
            <Icon name="maximize-2" />
          </button>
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
          if (ev.target === ev.currentTarget) setExpanded(false);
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
                data-action="collapse-browser"
                title="Minimize to corner"
                aria-label="Minimize browser view"
                onClick={() => setExpanded(false)}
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
                  onClick={() => setSelectedTabId(tab.tab_id)}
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
