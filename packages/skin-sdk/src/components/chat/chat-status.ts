import type { BotId, WorldBot } from "../../types.js";
import { channelDisplayName } from "../../utils/channels.js";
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

/** Short name of the group chat channel, shown after `#` (`workspace`). */
export function channelLabel(target: ChatTarget): string {
  return channelDisplayName(target.channelId);
}

/** The title of the conversation: `# workspace`, or the Bot's name. */
export function chatHeading(world: WorldStore, target: ChatTarget): string {
  if (target.mode === "group") return `# ${channelLabel(target)}`;
  return activeBot(world, target)?.name ?? target.botId ?? "Main Coordinator";
}

export interface WorkingStatus {
  busy: boolean;
  /** The text of the "working" row. Empty when nobody works. */
  label: string;
}

const IDLE: WorkingStatus = { busy: false, label: "" };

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
    return { busy: true, label: `${who} ${names.length === 1 ? "is" : "are"} working` };
  }
  const { sessionId } = conversation;
  const session = sessionId ? world.getSession(sessionId) : undefined;
  const turnOpen = sessionId ? world.getSessionTurns(sessionId).some((t) => !t.finished) : false;
  const busy =
    turnOpen || (session ? BUSY_STATES.has(session.state) : false) || conversation.sending;
  if (!busy) return IDLE;
  const name = activeBot(world, target)?.name ?? "Bot";
  const activity = session?.activity ?? "thinking";
  const what =
    session?.state === "queued" && !turnOpen
      ? "Starting"
      : (ACTIVITY_LABELS[activity] ?? "Working");
  return { busy: true, label: `${name} · ${what}…` };
}
