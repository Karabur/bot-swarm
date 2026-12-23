import { notifyBotChatsChanged } from "../../hooks/useBotChats.js";
import type { SkinSdkClient } from "../../ipc.js";
import type { BotId, ProjectId, SessionId, WorldBot, WorldProject } from "../../types.js";
import { GENERAL_LABEL } from "../../ui/ProjectIcon.js";
import { EVERYONE_LABEL, projectWorkspaceChannelId } from "../../utils/channels.js";
import { botWorksInProject, type WorldStore } from "../../world-store.js";
import { uploadOf, type OutgoingImage } from "../chat/attachments.js";
import { SEND_TIMEOUT_MS, SEND_WITH_IMAGES_TIMEOUT_MS, withTimeout } from "../chat/useChatActions.js";
import type { CrewPlace } from "./topics.js";

/** Who gets the first message of a topic, and what it is about. A `botId` of `null`: Everyone. */
export interface TopicTarget {
  botId: BotId | null;
  /** `null`: General. */
  projectId: ProjectId | null;
}

/** What the user chooses: a Bot for a Project (`null`: for General), or a Project for a Bot. */
export type TargetSubject = { projectId: ProjectId | null } | { botId: BotId };

/** One choice of the target menu. */
export interface TargetOption extends TopicTarget {
  bot?: WorldBot;
  project?: WorldProject;
  label: string;
  /** The Bot is already in the Project. Without it the menu asks first to add it. */
  member: boolean;
}

/**
 * The choices for `subject`: "Everyone" and the Bots of a Project, or "General" and the Projects
 * of a Bot; then the others that can join. Each Bot can work in General. A Bot that belongs to
 * one Project joins no other. Choices that do not contain `query` are left out.
 */
export function targetOptions(world: WorldStore, subject: TargetSubject, query = ""): TargetOption[] {
  let options: TargetOption[];
  if ("projectId" in subject) {
    const { projectId } = subject;
    const member = (bot: WorldBot): boolean => projectId === null || botWorksInProject(bot, projectId);
    options = world
      .getBots()
      .filter((bot) => member(bot) || !bot.project_id)
      .map((bot) => ({ botId: bot.id, projectId, bot, label: bot.name, member: member(bot) }));
    if (projectId !== null) options.unshift({ botId: null, projectId, label: EVERYONE_LABEL, member: true });
  } else {
    const bot = world.getBots().find((b) => b.id === subject.botId);
    if (!bot) return [];
    options = world
      .getProjects()
      .filter((project) => botWorksInProject(bot, project.id) || !bot.project_id)
      .map((project) => ({
        botId: bot.id,
        projectId: project.id,
        project,
        label: project.name,
        member: botWorksInProject(bot, project.id),
      }));
    options.unshift({ botId: bot.id, projectId: null, label: GENERAL_LABEL, member: true });
  }
  const q = query.trim().toLowerCase();
  const found = options.filter((o) => !q || `${o.label} ${o.bot?.role ?? ""}`.toLowerCase().includes(q));
  return [...found.filter((o) => o.member), ...found.filter((o) => !o.member)];
}

/**
 * Starts a topic with its first message and returns its place. "Everyone" is one conversation
 * for each Project, so the message goes there.
 */
export async function startTopic(
  client: SkinSdkClient,
  target: TopicTarget,
  body: string,
  images: OutgoingImage[],
): Promise<CrewPlace> {
  const { botId, projectId } = target;
  if (botId === null) {
    if (projectId === null) throw new Error("Choose a Bot first.");
    const channel_id = projectWorkspaceChannelId(projectId);
    await withTimeout(client.group_chat_post({ channel_id, project_id: projectId, body }), SEND_TIMEOUT_MS);
    return { kind: "everyone", projectId };
  }
  // As `/new` does: an empty chat of the Bot in the Project is used again.
  const { session_id } = await client.chat_command_run({
    name: "new",
    args: "",
    bot_id: botId,
    project_id: projectId,
    session_id: null,
  });
  const sessionId: SessionId = session_id;
  await withTimeout(
    client.chat_send_message({
      bot_id: botId,
      project_id: projectId,
      session_id: sessionId,
      body,
      ...(images.length > 0 ? { attachments: images.map(uploadOf) } : {}),
    }),
    images.length > 0 ? SEND_WITH_IMAGES_TIMEOUT_MS : SEND_TIMEOUT_MS,
  );
  notifyBotChatsChanged(client, botId);
  return { kind: "topic", door: "bot", botId, projectId, sessionId };
}
