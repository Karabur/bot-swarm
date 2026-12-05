import type { BotId, DrawerRequest, ProjectId } from "@bot-swarm/skin-sdk";
import type { WorldRenderEntity } from "./world-canvas.js";

/** The request for the context mounts panel of a Project. */
export function contextMountsRequest(projectId?: ProjectId): DrawerRequest {
  return { kind: "context_manager", projectId: projectId ?? "proj_default" };
}

/**
 * The panel that an entity of the world opens when the user activates it, or `null` when it
 * opens none. `leadBotId` is the Bot of the Command Tent.
 */
export function entityDrawerRequest(
  entity: WorldRenderEntity,
  projectId: ProjectId | undefined,
  leadBotId: BotId,
): DrawerRequest | null {
  switch (entity.kind) {
    case "command_tent":
      return { kind: "bot_chat", botId: leadBotId, projectId };
    case "hero":
      return entity.botId ? { kind: "bot_chat", botId: entity.botId, projectId } : null;
    case "quest_board":
      return { kind: "workflow_launcher", projectId };
    case "portal":
      return contextMountsRequest(projectId);
    case "monster":
    case "watchtower":
    case "minion":
      return entity.sessionId
        ? { kind: "session_inspector", sessionId: entity.sessionId }
        : null;
  }
}
