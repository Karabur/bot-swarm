import { useWorld, type BotId, type ProjectId } from "@bot-swarm/skin-sdk";

/** The Bot that the Command Tent and the Hero Sheet stand for: the first Bot of the Project. */
export function useLeadBotId(projectId?: ProjectId): BotId {
  return useWorld().getBots(projectId).at(0)?.id ?? "bot_main";
}
