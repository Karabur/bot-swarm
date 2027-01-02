import { useState, type ReactNode } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  BotId,
  ProjectId,
  SessionId,
  SessionKind,
  SessionState,
  WorldSession,
} from "../../types.js";
import { ProviderLogo } from "../../ui/Icon.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { errorMessage } from "../../utils/errors.js";
import "./ActiveSessionsRail.css";

export interface ActiveSessionsRailProps {
  /** Show only the sessions of this Project. */
  projectId?: ProjectId;
  /** Show only the sessions of this Bot. */
  botId?: BotId;
  /** Show only the sessions of this kind. Default: every kind but `chat`. */
  kindFilter?: SessionKind;
  /** The session whose card shows as selected. */
  selectedSessionId?: SessionId;
  onSelectSession?: (sessionId: SessionId) => void;
}

type RailAction = "stop" | "merge";

interface RailActionState {
  confirming?: RailAction;
  busy?: RailAction;
  result?: { ok: boolean; text: string };
}

const IDLE: RailActionState = {};
const ACTION_LABEL: Record<RailAction, string> = { stop: "Stop", merge: "Merge" };

function isFinished(state: SessionState): boolean {
  return state === "completed" || state === "failed" || state === "cancelled";
}

const STATE_TEXT: Record<SessionState, string> = {
  queued: "Starting",
  thinking: "Working",
  acting: "Working",
  waiting_subagents: "Working",
  waiting_input: "Needs you",
  completed: "Done",
  failed: "Failed",
  cancelled: "Stopped",
};

/** The state in the words of the design principles: `waiting_input` reads "Needs you". */
function stateText(state: SessionState): string {
  return STATE_TEXT[state] ?? state.replace(/_/g, " ");
}

const CLI_LABEL: Record<string, string> = {
  claude: "Claude",
  codex: "Codex",
  agy: "Antigravity",
  grok: "Grok",
};

/** `Claude` for `claude`, and `anthropic API` for `api:anthropic`. */
function agentLabel(providerId: string): string {
  if (providerId.startsWith("api:")) return `${providerId.slice(4)} API`;
  return CLI_LABEL[providerId] ?? providerId;
}

function percent(fraction: number): number {
  return Math.max(0, Math.min(100, Math.round(fraction * 100)));
}

/**
 * The background tasks and automations, live, each with an inline Stop or Merge (two clicks
 * each). Finished ones collapse into one group at the end.
 */
export function ActiveSessionsRail(props: ActiveSessionsRailProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  const [actionStates, setActionStates] = useState<Record<SessionId, RailActionState | undefined>>({});
  const [finishedOpen, setFinishedOpen] = useState(false);

  const sessions = world
    .getSessions({ projectId: props.projectId, botId: props.botId, kind: props.kindFilter })
    .filter((session) => props.kindFilter || session.kind !== "chat");
  const active = sessions.filter((session) => !isFinished(session.state));
  const finished = sessions.filter((session) => isFinished(session.state));
  const failedCount = finished.filter((session) => session.state === "failed").length;

  const setActionState = (sessionId: SessionId, state: RailActionState): void =>
    setActionStates((prev) => ({ ...prev, [sessionId]: state }));

  async function triggerAction(sessionId: SessionId, action: RailAction): Promise<void> {
    const current = actionStates[sessionId] ?? IDLE;
    if (current.busy) return;
    if (current.confirming !== action) {
      setActionState(sessionId, { confirming: action });
      return;
    }
    setActionState(sessionId, { busy: action });
    try {
      if (action === "stop") {
        await client.session_cancel({ session_id: sessionId });
        setActionState(sessionId, { result: { ok: true, text: "Stopped." } });
      } else {
        const res = await client.worktree_merge({ session_id: sessionId, cleanup: true });
        setActionState(sessionId, { result: { ok: res.outcome === "merged", text: res.message } });
      }
    } catch (err) {
      const verb = action === "stop" ? "Stop" : "Merge";
      setActionState(sessionId, { result: { ok: false, text: `${verb} failed: ${errorMessage(err)}` } });
    }
  }

  const renderCard = (session: WorldSession): ReactNode => (
    <SessionCard
      key={session.id}
      session={session}
      selected={session.id === props.selectedSessionId}
      action={actionStates[session.id] ?? IDLE}
      onSelect={() => props.onSelectSession?.(session.id)}
      onAction={(action) => void triggerAction(session.id, action)}
    />
  );

  return (
    <div className="bs-root bs-panel bs-rail">
      <div className="bs-rail-head">
        <h3 className="bs-rail-title">Background Tasks</h3>
        <span className="bs-badge" title={`${active.length} running`}>
          {active.length}
        </span>
      </div>
      {active.length === 0 && (
        <div className="bs-muted bs-rail-empty">
          No background tasks running. Press ⌘Enter in chat to spin one off.
        </div>
      )}
      {active.map(renderCard)}
      {finished.length > 0 && (
        <div className="bs-rail-done" data-testid="rail-done">
          <button
            type="button"
            className="bs-rail-done-toggle"
            data-action="toggle-finished"
            aria-expanded={finishedOpen}
            onClick={() => setFinishedOpen((value) => !value)}
          >
            <span className="bs-rail-done-chevron" aria-hidden="true">
              ›
            </span>
            <span className="bs-rail-done-label">{`Done (${finished.length})`}</span>
            {failedCount > 0 && <span className="bs-rail-done-failed">{`${failedCount} failed`}</span>}
          </button>
          {finishedOpen && finished.map(renderCard)}
        </div>
      )}
    </div>
  );
}

function SessionCard(props: {
  session: WorldSession;
  selected: boolean;
  action: RailActionState;
  onSelect: () => void;
  onAction: (action: RailAction) => void;
}): ReactNode {
  const { session, selected, action } = props;
  const { result } = action;
  const branch = session.worktree_branch;
  const canMerge = session.state === "completed" && Boolean(branch);

  return (
    <div
      className="bs-session-card"
      data-session-id={session.id}
      data-selected={selected}
      onClick={props.onSelect}
    >
      <div className="bs-session-top">
        <button type="button" className="bs-session-select bs-session-title" aria-pressed={selected}>
          <SessionAgent session={session} />
          <span className="bs-session-name">{session.title}</span>
        </button>
        <div className="bs-row">
          {!isFinished(session.state) ? (
            <ActionButton action="stop" title="Cancel task" state={action} onAction={props.onAction} />
          ) : (
            canMerge && (
              <ActionButton
                action="merge"
                title={`Merge ${branch}`}
                state={action}
                onAction={props.onAction}
              />
            )
          )}
        </div>
      </div>
      {session.state !== "completed" && (
        <div className="bs-session-meta" data-testid="session-meta">
          {stateText(session.state)}
        </div>
      )}
      {result && (
        <div className="bs-rail-result" role="status" data-testid="rail-result" data-ok={result.ok}>
          {result.text}
        </div>
      )}
      {typeof session.progress === "number" && (
        <div className="bs-progress-track">
          <div className="bs-progress-fill" style={{ width: `${percent(session.progress)}%` }} />
        </div>
      )}
    </div>
  );
}

/**
 * The logo of the agent that runs the session, tinted by its state (dimmed when cancelled, red
 * when failed). The state is in its title and label. Without a known agent: the state dot.
 */
function SessionAgent({ session }: { session: WorldSession }): ReactNode {
  const harness = session.harness;
  if (!harness) return <StatusDot state={session.state} />;
  const label = `${agentLabel(harness)} · ${stateText(session.state)}`;
  return (
    <span className="bs-session-agent" data-state={session.state} role="img" aria-label={label} title={label}>
      <ProviderLogo providerId={harness} className="bs-session-agent-logo" />
    </span>
  );
}

function ActionButton(props: {
  action: RailAction;
  title: string;
  state: RailActionState;
  onAction: (action: RailAction) => void;
}): ReactNode {
  const { action, title, state } = props;
  const label = ACTION_LABEL[action];
  const confirming = state.confirming === action;
  return (
    <button
      type="button"
      className={action === "merge" ? "bs-inline-btn bs-inline-merge" : "bs-inline-btn"}
      title={title}
      aria-label={confirming ? `Confirm: ${title}` : title}
      data-action={`${action}-session`}
      data-confirming={confirming}
      disabled={Boolean(state.busy)}
      onClick={(ev) => {
        ev.stopPropagation();
        props.onAction(action);
      }}
    >
      {state.busy === action ? "…" : confirming ? `Confirm ${label.toLowerCase()}?` : label}
    </button>
  );
}
