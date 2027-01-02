import { useEffect, useState, type ReactNode } from "react";
import type { ActivityKind, SessionToolCallView } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import type { IconName } from "../../utils/icons.js";

/** Maps a tool or session activity to a distinct Lucide icon name. */
export function iconForActivity(activity: ActivityKind): IconName {
  switch (activity) {
    case "waiting":
      return "clock";
    case "waiting_human":
      return "hand";
    case "reading":
      return "book-open";
    case "editing":
      return "pencil";
    case "testing":
      return "zap";
    case "committing":
      return "check";
    case "running_cli":
      return "code";
    case "chatting":
      return "message-square";
    case "thinking":
    case "idle":
      return "brain";
  }
}

/** Formats an elapsed duration in compact human-readable form (`12s`, `2m 05s`, `1h 04m`). */
export function formatDuration(durationMs: number, allowSubSecond: boolean): string {
  const clamped = Math.max(0, durationMs);
  const totalSecs = Math.floor(clamped / 1000);
  if (totalSecs < 1) return allowSubSecond ? "<1s" : "";
  if (totalSecs < 60) return `${totalSecs}s`;
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  if (mins < 60) return `${mins}m ${String(secs).padStart(2, "0")}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${String(remMins).padStart(2, "0")}m`;
}

export function useNowTick(active: boolean): number {
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setTick((t) => t + 1), 1000);
    return () => clearInterval(timer);
  }, [active]);
  return Date.now();
}

function toolStateAttr(call: SessionToolCallView): string {
  if (call.finished_at_ms !== undefined) return call.is_error ? "error" : "done";
  if (call.activity_kind === "waiting") return "waiting";
  if (call.activity_kind === "waiting_human") return "waiting_human";
  return "running";
}

function toolStateLabel(call: SessionToolCallView): string {
  if (call.finished_at_ms !== undefined) return call.is_error ? "Failed" : "Completed";
  if (call.activity_kind === "waiting") return "Waiting";
  if (call.activity_kind === "waiting_human") return "Waiting for you";
  return "Running";
}

function ToolCallRow({
  call,
  now,
}: {
  call: SessionToolCallView;
  now: number;
}): ReactNode {
  const [expanded, setExpanded] = useState(false);
  const finished = call.finished_at_ms !== undefined;
  const state = toolStateAttr(call);
  const icon: IconName = finished
    ? call.is_error
      ? "x"
      : "check"
    : iconForActivity(call.activity_kind);
  const elapsed = formatDuration((call.finished_at_ms ?? now) - call.started_at_ms, finished);

  return (
    <div
      className="bs-tool-item"
      data-tool-call={call.call_id}
      data-tool-state={state}
      data-expanded={expanded ? "true" : undefined}
    >
      <button
        type="button"
        className="bs-tool-row"
        data-action="toggle-tool-detail"
        aria-expanded={expanded}
        onClick={() => setExpanded((open) => !open)}
      >
        <Icon name={icon} className="bs-tool-icon" />
        <span className="bs-tool-summary" title={expanded ? undefined : call.summary}>
          {call.summary}
        </span>
        <span className="bs-tool-row-end">
          {elapsed && <span className="bs-tool-time">{elapsed}</span>}
          <Icon
            name={expanded ? "chevron-down" : "chevron-right"}
            className="bs-tool-expand-icon"
          />
        </span>
      </button>
      {expanded && (
        <div className="bs-tool-detail" data-testid="tool-call-detail">
          <div className="bs-tool-detail-meta">
            <span className="bs-tool-detail-name">{call.tool_name}</span>
            <span aria-hidden="true">·</span>
            <span>{toolStateLabel(call)}</span>
            {elapsed && (
              <>
                <span aria-hidden="true">·</span>
                <span>{elapsed}</span>
              </>
            )}
          </div>
          {call.detail && (
            <div className="bs-tool-detail-section">
              <div className="bs-tool-detail-label">Input</div>
              <pre className="bs-tool-detail-pre" data-testid="tool-call-input">
                {call.detail}
              </pre>
            </div>
          )}
          {call.output && (
            <div className="bs-tool-detail-section">
              <div className="bs-tool-detail-label">{call.is_error ? "Error" : "Output"}</div>
              <pre
                className="bs-tool-detail-pre"
                data-testid="tool-call-output"
                data-error={call.is_error ? "true" : undefined}
              >
                {call.output}
              </pre>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * Live tool calls for an active turn: every currently running call is always visible so the user
 * immediately sees what the Bot is running or waiting for, while completed calls stay tucked behind
 * a one-click disclosure.
 */
export function LiveToolCalls({ tools }: { tools: SessionToolCallView[] }): ReactNode {
  const [expanded, setExpanded] = useState(false);
  const running = tools.filter((t) => t.finished_at_ms === undefined);
  const completed = tools.filter((t) => t.finished_at_ms !== undefined);
  const now = useNowTick(running.length > 0);

  if (tools.length === 0) return null;

  const failedCount = completed.filter((t) => t.is_error).length;
  const lastDone = completed.at(-1);
  const countWord = `${completed.length} ${completed.length === 1 ? "tool call" : "tool calls"}`;
  const toggleLabel =
    running.length > 0
      ? `${completed.length} completed ${completed.length === 1 ? "step" : "steps"}`
      : lastDone
        ? `${countWord} · last: ${lastDone.summary}`
        : countWord;

  return (
    <div className="bs-tool-calls" data-testid="bot-tool-calls">
      {running.map((call) => (
        <ToolCallRow key={call.call_id} call={call} now={now} />
      ))}
      {completed.length > 0 && (
        <div className="bs-tool-history">
          <button
            type="button"
            className="bs-tool-toggle"
            data-action="toggle-tool-calls"
            aria-expanded={expanded}
            onClick={() => setExpanded((open) => !open)}
          >
            <Icon name={expanded ? "chevron-down" : "chevron-right"} className="bs-tool-chevron" />
            <span className="bs-tool-toggle-label" title={toggleLabel}>
              {toggleLabel}
            </span>
            {failedCount > 0 && (
              <span className="bs-tool-failed-count">
                · {failedCount} failed
              </span>
            )}
          </button>
          {expanded && (
            <div className="bs-tool-history-list">
              {completed.map((call) => (
                <ToolCallRow key={call.call_id} call={call} now={now} />
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** Compact collapsed disclosure of the tool calls that ran during a finished streamed reply. */
export function FinishedToolCalls({ tools }: { tools: SessionToolCallView[] }): ReactNode {
  const [expanded, setExpanded] = useState(false);
  if (tools.length === 0) return null;

  const failedCount = tools.filter((t) => t.is_error).length;
  const label = `${tools.length} ${tools.length === 1 ? "tool call" : "tool calls"}`;
  const now = Date.now();

  return (
    <div className="bs-msg-tools" data-testid="message-tool-calls">
      <button
        type="button"
        className="bs-tool-toggle"
        data-action="toggle-message-tool-calls"
        aria-expanded={expanded}
        onClick={() => setExpanded((open) => !open)}
      >
        <Icon name={expanded ? "chevron-down" : "chevron-right"} className="bs-tool-chevron" />
        <span className="bs-tool-toggle-label">{label}</span>
        {failedCount > 0 && (
          <span className="bs-tool-failed-count">
            · {failedCount} failed
          </span>
        )}
      </button>
      {expanded && (
        <div className="bs-tool-history-list">
          {tools.map((call) => (
            <ToolCallRow key={call.call_id} call={call} now={now} />
          ))}
        </div>
      )}
    </div>
  );
}
