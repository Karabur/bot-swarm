import type { ReactNode } from "react";
import { useWorld } from "../sdk-context.js";
import type { BotId, ProjectId, WorldBot } from "../types.js";
import { Icon } from "../ui/Icon.js";
import { StatusDot } from "../ui/StatusDot.js";
import { PROJECT_WORKSPACE_TOPIC, canonicalChannelId } from "../utils/channels.js";
import { ApprovalBadge } from "./approvals/ApprovalBadge.js";
import "./BotRoster.css";

export interface BotRosterProps {
  /** The Project whose Bots are listed. */
  projectId?: ProjectId | null;
  /** The Bot whose chat is open. */
  selectedBotId?: BotId;
  /** True when the Project's group chat is open (then no Bot is selected). */
  groupActive?: boolean;
  onSelectBot?: (botId: BotId) => void;
  /** The user opened the Project's group chat. */
  onSelectGroup?: (channelId: string) => void;
  onEditBot?: (botId: BotId) => void;
}

/** The Project's group chat and its Bots, one click each. */
export function BotRoster(props: BotRosterProps): ReactNode {
  const world = useWorld();
  const bots = world.getBots(props.projectId);
  // The Project's group chat: one channel id on every client (review-3 U24).
  const groupChannelId = canonicalChannelId(PROJECT_WORKSPACE_TOPIC, props.projectId);

  return (
    <div className="bs-root bs-panel bs-roster">
      <SectionHead label="Group chat" />
      <button
        type="button"
        className="bs-nav-item"
        data-action="select-group-chat"
        data-selected={Boolean(props.groupActive)}
        onClick={() => props.onSelectGroup?.(groupChannelId)}
      >
        <div className="bs-nav-left">
          <span className="bs-hash">#</span>
          <span className="bs-bot-name">{PROJECT_WORKSPACE_TOPIC}</span>
        </div>
        {props.projectId && (
          <div className="bs-nav-right">
            <ApprovalBadge project_id={props.projectId} />
          </div>
        )}
      </button>

      <SectionHead label="Bots" />
      {bots.length === 0 && <div className="bs-muted bs-roster-empty">No Bots in this Project yet.</div>}
      {bots.map((bot) => (
        <BotRow
          key={bot.id}
          bot={bot}
          projectId={props.projectId ?? null}
          selected={!props.groupActive && bot.id === props.selectedBotId}
          onSelect={() => props.onSelectBot?.(bot.id)}
          onEdit={() => props.onEditBot?.(bot.id)}
        />
      ))}
    </div>
  );
}

function SectionHead({ label }: { label: string }): ReactNode {
  return (
    <div className="bs-section-head">
      <span className="bs-section-label">{label}</span>
    </div>
  );
}

function BotRow(props: {
  bot: WorldBot;
  projectId: ProjectId | null;
  selected: boolean;
  onSelect: () => void;
  onEdit: () => void;
}): ReactNode {
  const { bot } = props;
  const { state, activeSessionCount } = useWorld().getBotAggregateState(bot.id);
  const subtitle =
    bot.activity && bot.activity !== "idle" ? bot.activity.replace(/_/g, " ") : (bot.role ?? "");

  return (
    <div className="bs-row-wrap">
      <button
        type="button"
        className="bs-nav-item bs-bot-card"
        data-bot-id={bot.id}
        data-selected={props.selected}
        onClick={props.onSelect}
      >
        <div className="bs-nav-left">
          <StatusDot state={state} />
          <div className="bs-bot-meta">
            <span className="bs-bot-name">{bot.name}</span>
            {subtitle && <span className="bs-bot-sub">{subtitle}</span>}
          </div>
        </div>
        <div className="bs-nav-right">
          <ApprovalBadge bot_id={bot.id} project_id={props.projectId} />
          <span className="bs-count-pill" data-session-count={activeSessionCount}>
            {activeSessionCount}
          </span>
        </div>
      </button>
      <button
        type="button"
        className="bs-edit-trigger"
        data-edit-bot={bot.id}
        title={`Edit ${bot.name}`}
        aria-label={`Edit ${bot.name}`}
        onClick={props.onEdit}
      >
        <Icon name="pencil" />
      </button>
    </div>
  );
}
