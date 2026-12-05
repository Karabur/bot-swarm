import { useState, type ReactNode } from "react";
import {
  ActiveSessionsRail,
  BotRoster,
  ChatPane,
  NodeProjectSwitcher,
  useDrawer,
  useWorld,
  type BotId,
  type NodeId,
  type ProjectId,
} from "@bot-swarm/skin-sdk";
import { SidebarFooter } from "./SidebarFooter.js";
import { useChatShortcuts } from "./useChatShortcuts.js";

/**
 * The default skin: a native split view built only from Skin SDK components. Left: Projects
 * and Bots. Center: the conversation. Right: the background Tasks, shown when there are any.
 */
export function ClassicDashboard(): ReactNode {
  const world = useWorld();
  const drawer = useDrawer();
  const [nodeId, setNodeId] = useState<NodeId>();
  const [pickedProjectId, setPickedProjectId] = useState<ProjectId>();
  const [pickedBotId, setPickedBotId] = useState<BotId>();
  const [groupChat, setGroupChat] = useState(false);
  // null: the Tasks rail opens by itself when there are Tasks.
  const [tasksPinnedOpen, setTasksPinnedOpen] = useState<boolean | null>(null);

  // The user's picks, while they exist in the World; else the first Project and Bot.
  const projectId = pickedProjectId ?? world.getProjects().at(0)?.id;
  const bots = world.getBots(projectId);
  const botId = bots.find((bot) => bot.id === pickedBotId)?.id ?? bots.at(0)?.id;

  const openBotChat = (id: BotId): void => {
    setPickedBotId(id);
    setGroupChat(false);
  };
  useChatShortcuts({
    onGroupChat: () => setGroupChat(true),
    onBotChat: (index) => {
      const bot = world.getBots(projectId).at(index);
      if (bot) openBotChat(bot.id);
      return Boolean(bot);
    },
  });

  // In a Bot's chat the Tasks rail lists that Bot's Tasks; in the group chat, the Project's.
  const tasksBotId = groupChat ? undefined : botId;
  const taskCount = world
    .getSessions({ projectId, botId: tasksBotId })
    .filter((session) => session.kind !== "chat").length;
  const tasksOpen = tasksPinnedOpen ?? taskCount > 0;
  const inspectSession = (sessionId: string): void =>
    drawer.open({ kind: "session_inspector", sessionId });

  return (
    <div className="dash-shell">
      <aside className="dash-sidebar">
        <div className="dash-sidebar-scroll">
          <NodeProjectSwitcher
            selectedNodeId={nodeId}
            selectedProjectId={projectId}
            onSelectNode={setNodeId}
            onSelectProject={setPickedProjectId}
            onCreateProject={() =>
              drawer.open({ kind: "project_create", onCreated: setPickedProjectId })
            }
          />
          {/* A Bot's soul is edited from the pencil button on its roster row. */}
          <BotRoster
            projectId={projectId}
            selectedBotId={botId}
            groupActive={groupChat}
            onSelectBot={openBotChat}
            onSelectGroup={() => setGroupChat(true)}
            onEditBot={(id) => drawer.open({ kind: "bot_editor", botId: id })}
          />
        </div>
        <SidebarFooter projectId={projectId} />
      </aside>

      <main className="dash-stage">
        <div className="dash-stage-actions">
          <button
            type="button"
            className="dash-pill-btn"
            data-action="toggle-tasks-rail"
            data-active={tasksOpen}
            onClick={() => setTasksPinnedOpen(!tasksOpen)}
          >
            {taskCount > 0 ? `Tasks · ${taskCount}` : "Tasks"}
          </button>
        </div>
        <ChatPane
          mode={groupChat ? "group" : "dm"}
          projectId={projectId}
          botId={botId}
          onTaskSpawned={() => setTasksPinnedOpen(true)}
          onInspectSession={inspectSession}
        />
      </main>

      <aside className="dash-tasks-drawer" data-collapsed={!tasksOpen}>
        <ActiveSessionsRail
          projectId={projectId}
          botId={tasksBotId}
          onSelectSession={inspectSession}
        />
      </aside>
    </div>
  );
}
