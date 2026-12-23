import type { BotId, SessionId, WorldBot } from "../../types.js";
import { EVERYONE_LABEL, PROJECT_WORKSPACE_TOPIC, channelDisplayName } from "../../utils/channels.js";
import type { WorldStore } from "../../world-store.js";
import type { ChatTarget, Conversation } from "./conversation.js";

/** Session states in which a Bot is still working on a chat turn. */
const BUSY_STATES = new Set(["queued", "thinking", "acting"]);

/** Words for the "working" row, by the Bot's current activity. */
const ACTIVITY_LABELS: Record<string, string> = {
  thinking: "Thinking",
  reading: "Reading files",
  editing: "Editing files",
  running_cli: "Running commands",
  testing: "Running tests",
  committing: "Committing",
  chatting: "Writing",
  waiting_human: "Waiting for you",
};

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
}

const IDLE: WorkingStatus = { busy: false, botWorking: false, label: "" };
/** The pane's message is on its way and the Bot has not started on it. */
const SENDING: WorkingStatus = { busy: true, botWorking: false, label: "Sending…" };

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
    const names = world
      .getBots(target.projectId)
      .filter((b) => b.state === "working")
      .map((b) => b.name);
    if (names.length === 0) return IDLE;
    const who = names.length <= 2 ? names.join(" and ") : `${names.length} Bots`;
    const label = `${who} ${names.length === 1 ? "is" : "are"} working`;
    return { busy: true, botWorking: true, label };
  }
  const { sessionId } = conversation;
  const session = sessionId ? world.getSession(sessionId) : undefined;
  const turnOpen = sessionId ? world.getSessionTurns(sessionId).some((t) => !t.finished) : false;
  if (!(sessionId && botWorksIn(world, sessionId))) return conversation.sending ? SENDING : IDLE;
  const activity = session?.activity ?? "thinking";
  const what =
    session?.state === "queued" && !turnOpen
      ? "Starting"
      : (ACTIVITY_LABELS[activity] ?? "Working");
  return { busy: true, botWorking: true, label: `${what}…` };
}
