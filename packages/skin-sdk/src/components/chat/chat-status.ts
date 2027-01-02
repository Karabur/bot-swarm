import type {
  ActivityKind,
  BotId,
  SessionId,
  SessionToolCallView,
  WorldBot,
} from "../../types.js";
import { EVERYONE_LABEL, PROJECT_WORKSPACE_TOPIC, channelDisplayName } from "../../utils/channels.js";
import type { WorldStore } from "../../world-store.js";
import type { ChatTarget, Conversation } from "./conversation.js";

/** Session states in which a Bot is still working on a chat turn. */
const BUSY_STATES = new Set(["queued", "thinking", "acting", "waiting_subagents"]);

/** Words for the "working" row, by the Bot's current activity. */
const ACTIVITY_LABELS: Record<string, string> = {
  thinking: "Thinking",
  waiting: "Waiting",
  reading: "Reading files",
  editing: "Editing files",
  running_cli: "Running commands",
  testing: "Running tests",
  committing: "Committing",
  chatting: "Writing",
  waiting_human: "Waiting for you",
};

/** Visual phase of the working indicator so thinking, tool execution, and waiting look distinct. */
export type WorkingPhase =
  | "idle"
  | "sending"
  | "thinking"
  | "working"
  | "waiting"
  | "waiting_human";

/** The Bot that a direct chat talks to: the chosen Bot, or the first Bot of the Project. */
export function targetBotId(world: WorldStore, target: ChatTarget): BotId | undefined {
  return target.botId ?? world.getBots(target.projectId)[0]?.id;
}

/** The World's record of the Bot of a direct chat. */
export function activeBot(world: WorldStore, target: ChatTarget): WorldBot | undefined {
  const bots = world.getBots(target.projectId);
  if (!target.botId) return bots[0];
  const byId = (bot: WorldBot): boolean => bot.id === target.botId;
  return bots.find(byId) ?? world.getBots().find(byId);
}

/** The name of the group chat: "Everyone" for the Project's own channel, else `#name`. */
export function channelLabel(target: ChatTarget): string {
  const name = channelDisplayName(target.channelId);
  return name === PROJECT_WORKSPACE_TOPIC ? EVERYONE_LABEL : `#${name}`;
}

/** The title of the conversation: "Everyone", or the Bot's name. */
export function chatHeading(world: WorldStore, target: ChatTarget): string {
  if (target.mode === "group") return channelLabel(target);
  return activeBot(world, target)?.name ?? target.botId ?? "Main Coordinator";
}

/** Whether the Bot works on a turn of chat `sessionId` now: queued, or a turn is open. */
export function botWorksIn(world: WorldStore, sessionId: SessionId): boolean {
  const session = world.getSession(sessionId);
  if (session && BUSY_STATES.has(session.state)) return true;
  return world.getSessionTurns(sessionId).some((t) => !t.finished);
}

export interface WorkingStatus {
  /** The Bot works, or the pane's message is on its way to the host. */
  busy: boolean;
  /**
   * The Bot itself works on a turn (not only the pane's own send). Only then can a message
   * queue behind the reply or steer it.
   */
  botWorking: boolean;
  /** The text of the "working" row. Empty when nobody works. */
  label: string;
  /** Distinct phase (`thinking` vs `waiting` vs `working` vs `waiting_human`). */
  phase: WorkingPhase;
  /** Fine-grained activity driving icon choice. */
  activity: ActivityKind;
  /** Tool calls currently in flight during the active turn. */
  activeTools: SessionToolCallView[];
  /** Every tool call observed in the active turn (completed and in flight), oldest first. */
  turnTools: SessionToolCallView[];
  /** Epoch ms when the active turn started, when known from telemetry. */
  startedAtMs?: number;
}

const EMPTY_TOOLS: SessionToolCallView[] = [];

const IDLE: WorkingStatus = {
  busy: false,
  botWorking: false,
  label: "",
  phase: "idle",
  activity: "idle",
  activeTools: EMPTY_TOOLS,
  turnTools: EMPTY_TOOLS,
};

/** The pane's message is on its way and the Bot has not started on it. */
const SENDING: WorkingStatus = {
  busy: true,
  botWorking: false,
  label: "Sending…",
  phase: "sending",
  activity: "thinking",
  activeTools: EMPTY_TOOLS,
  turnTools: EMPTY_TOOLS,
};

function phaseForActivity(activity: ActivityKind): WorkingPhase {
  switch (activity) {
    case "waiting_human":
      return "waiting_human";
    case "waiting":
      return "waiting";
    case "reading":
    case "editing":
    case "running_cli":
    case "testing":
    case "committing":
      return "working";
    case "thinking":
    case "chatting":
    case "idle":
      return "thinking";
  }
}

/** Plausible Unix epoch ms (after 2001); ignores synthetic small timestamps in test fixtures. */
const MIN_EPOCH_MS = 1_000_000_000_000;

function validEpochMs(ms: number | undefined): number | undefined {
  return ms !== undefined && ms >= MIN_EPOCH_MS ? ms : undefined;
}

function turnStartMs(
  busySinceMs: number | undefined,
  turnTools: SessionToolCallView[],
  turnStartedAtMs: number | undefined,
  sessionUpdatedAtMs: number | undefined,
): number | undefined {
  let earliest = validEpochMs(busySinceMs);
  const consider = (ms: number | undefined): void => {
    const valid = validEpochMs(ms);
    if (valid !== undefined && (earliest === undefined || valid < earliest)) {
      earliest = valid;
    }
  };
  consider(turnStartedAtMs);
  for (const tool of turnTools) {
    consider(tool.started_at_ms);
  }
  return earliest ?? validEpochMs(sessionUpdatedAtMs);
}

function dominantToolActivity(activeTools: SessionToolCallView[]): ActivityKind | undefined {
  if (activeTools.some((t) => t.activity_kind === "waiting_human")) return "waiting_human";
  if (activeTools.some((t) => t.activity_kind === "waiting")) return "waiting";
  return activeTools.at(-1)?.activity_kind;
}

/**
 * Whether the Bot (DM) or any Bot of the Project (group) is working now, and what to show.
 * In a DM the Bot works while its chat session is queued or running a turn.
 */
export function workingStatus(
  world: WorldStore,
  target: ChatTarget,
  conversation: Conversation,
): WorkingStatus {
  if (target.mode === "group") {
    const workingBots = world.getBots(target.projectId).filter((b) => b.state === "working");
    if (workingBots.length === 0) return IDLE;
    const names = workingBots.map((b) => b.name);
    const who = names.length <= 2 ? names.join(" and ") : `${names.length} Bots`;
    const allWaiting = workingBots.every((b) => b.activity === "waiting");
    const verb = allWaiting ? "waiting" : "working";
    const label = `${who} ${names.length === 1 ? "is" : "are"} ${verb}`;
    return {
      busy: true,
      botWorking: true,
      label,
      phase: allWaiting ? "waiting" : "thinking",
      activity: allWaiting ? "waiting" : "thinking",
      activeTools: EMPTY_TOOLS,
      turnTools: EMPTY_TOOLS,
    };
  }
  const { sessionId } = conversation;
  const session = sessionId ? world.getSession(sessionId) : undefined;
  const turns = sessionId ? world.getSessionTurns(sessionId) : [];
  let openTurn = undefined;
  for (let i = turns.length - 1; i >= 0; i--) {
    if (!turns[i].finished) {
      openTurn = turns[i];
      break;
    }
  }
  const turnOpen = openTurn !== undefined;
  if (!(sessionId && botWorksIn(world, sessionId))) return conversation.sending ? SENDING : IDLE;

  const turnTools = openTurn?.tool_calls ?? EMPTY_TOOLS;
  const activeTools = turnTools.filter((t) => t.finished_at_ms === undefined);
  const activity: ActivityKind =
    session?.state === "waiting_subagents"
      ? "waiting"
      : (dominantToolActivity(activeTools) ?? session?.activity ?? "thinking");
  const phase = phaseForActivity(activity);
  const what =
    session?.state === "queued" && !turnOpen
      ? "Starting"
      : session?.state === "waiting_subagents"
        ? "Waiting for subagents"
        : (ACTIVITY_LABELS[activity] ?? "Working");
  return {
    busy: true,
    botWorking: true,
    label: `${what}…`,
    phase,
    activity,
    activeTools,
    turnTools,
    startedAtMs: turnStartMs(
      world.getSessionBusySince(sessionId),
      turnTools,
      openTurn?.started_at_ms,
      session && BUSY_STATES.has(session.state) ? session.updated_at_ms : undefined,
    ),
  };
}
