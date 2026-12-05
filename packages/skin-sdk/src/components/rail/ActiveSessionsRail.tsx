import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId, SessionId, SessionKind, WorldSession } from "../../types.js";
import { FinishedTasks } from "./FinishedTasks.js";
import { SessionCard } from "./SessionCard.js";
import { isFinished } from "./session-state.js";
import { useRailActions } from "./useRailActions.js";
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

/**
 * The background tasks and automations, live, each with an inline Stop or Merge (two clicks
 * each). Finished ones collapse into one group at the end.
 */
export function ActiveSessionsRail(props: ActiveSessionsRailProps): ReactNode {
  const world = useWorld();
  const actions = useRailActions();
  const sessions = world
    .getSessions({ projectId: props.projectId, botId: props.botId, kind: props.kindFilter })
    .filter((session) => props.kindFilter || session.kind !== "chat");
  const active = sessions.filter((session) => !isFinished(session.state));
  const finished = sessions.filter((session) => isFinished(session.state));

  const card = (session: WorldSession): ReactNode => (
    <SessionCard
      key={session.id}
      session={session}
      selected={session.id === props.selectedSessionId}
      action={actions.stateOf(session.id)}
      onSelect={() => props.onSelectSession?.(session.id)}
      onAction={(action) => void actions.trigger(session.id, action)}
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
      {active.map(card)}
      <FinishedTasks
        count={finished.length}
        failed={finished.filter((session) => session.state === "failed").length}
      >
        {finished.map(card)}
      </FinishedTasks>
    </div>
  );
}
