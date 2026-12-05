import type { ReactNode } from "react";
import { useDrawer, type DrawerRequest, type ProjectId } from "@bot-swarm/skin-sdk";
import { contextMountsRequest } from "./drawer-requests.js";
import { useLeadBotId } from "./useLeadBotId.js";

interface QuickAction {
  /** The name of the feature in the words of the RPG world. */
  label: string;
  /** The name of the feature in Bot Swarm's own terms (tooltip and accessible name). */
  meaning: string;
  action: string;
  request: DrawerRequest;
}

/** The buttons of the top bar that open the panels of the selected Project. */
export function QuickActions({ projectId }: { projectId?: ProjectId }): ReactNode {
  const drawer = useDrawer();
  const leadBotId = useLeadBotId(projectId);
  const actions: QuickAction[] = [
    {
      label: "Quest Board",
      meaning: "Workflows",
      action: "open-quest-board",
      request: { kind: "workflow_launcher", projectId },
    },
    {
      label: "Portals",
      meaning: "Project context mounts",
      action: "open-portals",
      request: contextMountsRequest(projectId),
    },
    {
      label: "Hero Sheet",
      meaning: "Edit Bot",
      action: "open-hero-editor",
      request: { kind: "bot_editor", botId: leadBotId },
    },
    {
      label: "Packages",
      meaning: "Packages and skins",
      action: "open-packages",
      request: { kind: "package_manager" },
    },
  ];

  return (
    <div className="rpg-quick-actions">
      {actions.map(({ label, meaning, action, request }) => (
        <button
          key={action}
          type="button"
          className="rpg-btn"
          data-action={action}
          title={meaning}
          aria-label={`${label}: ${meaning}`}
          onClick={() => drawer.open(request)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}
