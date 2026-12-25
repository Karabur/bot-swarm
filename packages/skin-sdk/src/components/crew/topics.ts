import type { ChatListItem } from "../../ipc.js";
import type {
  ApprovalsState,
  BotId,
  ProjectId,
  SelectedProjectFile,
  SessionId,
  SessionState,
  WorldProject,
  WorldSession,
} from "../../types.js";
import type { WorldStore } from "../../world-store.js";
import type { FocusMessage } from "../chat/conversation.js";

/** The side the user came from: a Bot, or a Project. Both lead to the same topics. */
export type Door = "bot" | "project";

/**
 * Where the user is. A `page` lists topics: all of a Bot, all of a Project, or those of one Bot
 * in one Project (both ids). A `projectId` of `null` is General: no Project.
 */
export type CrewPlace =
  | { kind: "overview"; draft?: string }
  | { kind: "page"; door: Door; botId?: BotId; projectId?: ProjectId | null }
  | {
      kind: "topic";
      door: Door;
      botId: BotId;
      projectId: ProjectId | null;
      sessionId: SessionId;
      message?: FocusMessage;
    }
  | { kind: "everyone"; projectId: ProjectId; message?: FocusMessage }
  | { kind: "files"; projectId: ProjectId; file?: SelectedProjectFile | null };

export type OpenPlace = (place: CrewPlace) => void;

/** `needs`: it waits for the user. `working`: a Bot works on it. */
export type TopicSign = "needs" | "working" | null;

/** One conversation with one Bot: a direct chat session. */
export interface Topic {
  botId: BotId;
  /** `null`: General. */
  projectId: ProjectId | null;
  sessionId: SessionId;
  title: string;
  /** The start of the last message; `null` without one. */
  lastText: string | null;
  lastFromUser: boolean;
  sign: TopicSign;
  /** The Bot works or waits in it: it cannot be finished before that stops. */
  busy: boolean;
  updatedAt: number;
  finished: boolean;
}

/** The topics of one Bot in one Project, newest first. */
export interface TopicGroup {
  botId: BotId;
  projectId: ProjectId | null;
  topics: Topic[];
}

const WORKING: ReadonlySet<SessionState> = new Set<SessionState>([
  "queued",
  "thinking",
  "acting",
  "waiting_subagents",
]);

/** The host's title of a chat without a message. */
const BLANK_TITLE = "New chat";
export const NEW_TOPIC_LABEL = "New topic";

function signOf(states: Array<SessionState | undefined>): TopicSign {
  if (states.includes("waiting_input")) return "needs";
  return states.some((s) => s && WORKING.has(s)) ? "working" : null;
}

/**
 * Every topic of the crew, newest first. A topic also shows the state of the Tasks it started.
 * An approval names a Bot and a Project, not a chat, and shows in each chat of the two: it
 * marks the newest open topic there.
 */
export function crewTopics(
  world: WorldStore,
  chats: ReadonlyMap<BotId, ChatListItem[]>,
  approvals: ApprovalsState,
): Topic[] {
  const taskStates = new Map<SessionId, SessionState[]>();
  for (const session of world.getSessions()) {
    if (session.kind === "chat" || !session.origin_session_id) continue;
    const states = taskStates.get(session.origin_session_id) ?? [];
    states.push(session.state);
    taskStates.set(session.origin_session_id, states);
  }
  const topics = world.getBots().flatMap((bot) =>
    (chats.get(bot.id) ?? []).map((chat): Topic => {
      const own = signOf([world.getSession(chat.session_id)?.state]);
      const finished = chat.finished_at_ms != null;
      return {
        botId: bot.id,
        projectId: chat.project_id ?? null,
        sessionId: chat.session_id,
        title: chat.title === BLANK_TITLE ? NEW_TOPIC_LABEL : chat.title,
        lastText: chat.last_text ?? null,
        lastFromUser: chat.last_from_user === true,
        sign: finished ? null : (own ?? signOf(taskStates.get(chat.session_id) ?? [])),
        busy: own !== null,
        updatedAt: chat.updated_at_ms,
        finished,
      };
    }),
  );
  topics.sort((a, b) => b.updatedAt - a.updatedAt);
  for (const item of approvals.waiting) {
    const topic = topicOfApproval(topics, item);
    if (topic) topic.sign = "needs";
  }
  return topics;
}

function topicOfApproval(
  topics: Topic[],
  item: { bot_id?: BotId | null; project_id?: ProjectId | null },
): Topic | undefined {
  return topics.find(
    (t) => !t.finished && t.botId === item.bot_id && (!item.project_id || t.projectId === item.project_id),
  );
}

/** A decision that no topic shows, by its owner: the place where the user can answer it. */
export interface LooseDecision {
  botId: BotId | null;
  projectId: ProjectId | null;
  place: CrewPlace;
}

/** The approvals of a Bot or a Project without an open topic, one for each owner. */
function looseDecisions(
  world: WorldStore,
  topics: Topic[],
  approvals: ApprovalsState,
): LooseDecision[] {
  const found = new Map<string, LooseDecision>();
  const projectIds = new Set(world.getProjects().map((p) => p.id));
  for (const item of approvals.waiting) {
    const projectId = item.project_id && projectIds.has(item.project_id) ? item.project_id : null;
    const botId = world.getBots().find((b) => b.id === item.bot_id)?.id ?? null;
    if (botId ? topicOfApproval(topics, item) : !projectId) continue;
    const place: CrewPlace = botId
      ? { kind: "page", door: "bot", botId, ...(projectId ? { projectId } : {}) }
      : { kind: "everyone", projectId: projectId as ProjectId };
    found.set(`${botId}|${projectId}`, { botId, projectId, place });
  }
  return Array.from(found.values());
}

const ENDED: ReadonlySet<SessionState> = new Set<SessionState>(["completed", "failed", "cancelled"]);

/** Everything that is open now, for the Overview and its count. */
export interface OpenWork {
  waiting: Topic[];
  working: Topic[];
  quiet: Topic[];
  loose: LooseDecision[];
  /** Work that no topic shows: a routine, or a Task that the user started elsewhere. */
  otherWaiting: WorldSession[];
  otherWorking: WorldSession[];
  /** How many things need the user. */
  waitingCount: number;
}

export function openWork(world: WorldStore, topics: Topic[], approvals: ApprovalsState): OpenWork {
  const bySign = (sign: TopicSign): Topic[] => topics.filter((t) => !t.finished && t.sign === sign);
  const known = new Set(topics.map((t) => t.sessionId));
  const other = world
    .getSessions()
    .filter((s) => s.kind !== "chat" && !ENDED.has(s.state) && !known.has(s.origin_session_id ?? ""));
  const waiting = bySign("needs");
  const loose = looseDecisions(world, topics, approvals);
  const otherWaiting = other.filter((s) => s.state === "waiting_input");
  return {
    waiting,
    working: bySign("working"),
    quiet: bySign(null),
    loose,
    otherWaiting,
    otherWorking: other.filter((s) => s.state !== "waiting_input"),
    waitingCount: waiting.length + loose.length + otherWaiting.length,
  };
}

/** The Projects of this computer, in the order of the left side. */
export function crewProjects(world: WorldStore): WorldProject[] {
  return world.getProjects(world.getNodes().find((node) => node.is_local)?.id);
}

/**
 * `topics` in groups of one Bot and one Project. Groups of one Bot follow the order of the
 * Projects with General last; groups of one Project follow the order of the Bots.
 */
export function groupTopics(world: WorldStore, topics: Topic[], door: Door): TopicGroup[] {
  const order =
    door === "bot"
      ? [...crewProjects(world), ...world.getProjects()].map((p) => p.id)
      : world.getBots().map((b) => b.id);
  const rank = (group: TopicGroup): number => {
    if (door === "bot" && group.projectId === null) return Number.MAX_SAFE_INTEGER;
    const index = order.indexOf(door === "bot" ? (group.projectId ?? "") : group.botId);
    return index < 0 ? order.length : index;
  };
  const groups = new Map<string, TopicGroup>();
  for (const topic of topics) {
    const key = `${topic.botId}|${topic.projectId ?? ""}`;
    const group = groups.get(key);
    if (group) group.topics.push(topic);
    else groups.set(key, { botId: topic.botId, projectId: topic.projectId, topics: [topic] });
  }
  return Array.from(groups.values()).sort((a, b) => rank(a) - rank(b));
}

/**
 * Every Bot of `projectId` in the user's order, with its open topics in that Project. A Bot
 * that has no open topic here still has a group (with an empty list), and a detached Bot with
 * an open topic here stays visible until its topics finish.
 */
export function projectBotGroups(
  world: WorldStore,
  projectId: ProjectId,
  topics: Topic[],
): TopicGroup[] {
  const byBot = new Map<BotId, TopicGroup>();
  for (const bot of world.getBots(projectId)) {
    byBot.set(bot.id, { botId: bot.id, projectId, topics: [] });
  }
  for (const topic of topics) {
    const group = byBot.get(topic.botId);
    if (group) group.topics.push(topic);
    else byBot.set(topic.botId, { botId: topic.botId, projectId, topics: [topic] });
  }
  const order = world.getBots().map((b) => b.id);
  const rank = (group: TopicGroup): number => {
    const index = order.indexOf(group.botId);
    return index < 0 ? order.length : index;
  };
  return Array.from(byBot.values()).sort((a, b) => rank(a) - rank(b));
}

/** The one sign for a list of topics: "needs you" wins. */
export function bestSign(topics: Topic[]): TopicSign {
  if (topics.some((t) => t.sign === "needs")) return "needs";
  return topics.some((t) => t.sign === "working") ? "working" : null;
}

export function countLabel(count: number, one: string): string {
  return `${count} ${one}${count === 1 ? "" : "s"}`;
}

/** The place of a topic, from one of the two doors. */
export function placeOfTopic(topic: Topic, door: Door): CrewPlace {
  const { botId, projectId, sessionId } = topic;
  // General has no row under Projects.
  return { kind: "topic", door: projectId === null ? "bot" : door, botId, projectId, sessionId };
}
