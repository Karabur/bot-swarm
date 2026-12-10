import { useEffect, useEffectEvent, useState, type ReactNode } from "react";
import {
  ActiveSessionsRail,
  ApprovalBadge,
  BotRoster,
  ChatPane,
  Icon,
  NodeProjectSwitcher,
  useDrawer,
  useSkinClient,
  useWorld,
  type BotId,
  type IconName,
  type NodeId,
  type ProjectId,
  type SessionId,
} from "@bot-swarm/skin-sdk";

/** The chat the user opened: a direct chat session of a Bot in a Project. */
interface OpenChat {
  projectId?: ProjectId;
  botId: BotId;
  sessionId: SessionId;
}

/**
 * The default skin: a native split view built only from Skin SDK components. Left: Projects
 * and Bots. Center: the conversation. Right: the background Tasks, shown when there are any.
 */
export function ClassicDashboard(): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const [nodeId, setNodeId] = useState<NodeId>();
  const [pickedProjectId, setPickedProjectId] = useState<ProjectId>();
  const [pickedBotId, setPickedBotId] = useState<BotId>();
  const [groupChat, setGroupChat] = useState(false);
  const [openChat, setOpenChat] = useState<OpenChat>();
  // null: the Tasks rail opens by itself when there are Tasks.
  const [tasksPinnedOpen, setTasksPinnedOpen] = useState<boolean | null>(null);

  // The user's picks while they still exist in the World; otherwise the first Project and Bot.
  const projects = world.getProjects(nodeId);
  const projectId =
    projects.find((project) => project.id === pickedProjectId)?.id ?? projects.at(0)?.id;
  const bots = world.getBots(projectId);
  const botId = bots.find((bot) => bot.id === pickedBotId)?.id ?? bots.at(0)?.id;

  // The open chat of the Bot, when the user (or the pane) named one; else the pane shows the
  // Bot's most recent chat.
  const sessionId =
    openChat && openChat.botId === botId && openChat.projectId === projectId
      ? openChat.sessionId
      : undefined;

  /** Opens a chat of Bot `id`: `chatId`, or the one the pane shows for it. */
  const openBotChat = (id: BotId, chatId?: SessionId): void => {
    setPickedBotId(id);
    setGroupChat(false);
    setOpenChat(chatId ? { projectId, botId: id, sessionId: chatId } : undefined);
  };

  // Global shortcuts: ⌘0 opens the Project group chat, ⌘1..⌘9 open Bots by roster position.
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      ev.preventDefault();
      setGroupChat(true);
      return;
    }
    const index = Number(ev.key) - 1;
    const bot = index >= 0 && index < 9 ? world.getBots(projectId).at(index) : undefined;
    if (bot) {
      ev.preventDefault();
      openBotChat(bot.id);
    }
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const tasksBotId = groupChat ? undefined : botId;
  const taskCount = world
    .getSessions({ projectId, botId: tasksBotId })
    .filter((session) => session.kind !== "chat").length;
  const tasksOpen = tasksPinnedOpen ?? taskCount > 0;
  const inspectSession = (sessionId: string): void =>
    drawer.open({ kind: "session_inspector", sessionId });

  const footerActions: Array<{
    label: string;
    action: string;
    icon: IconName;
    onClick: () => void;
    /** A sign that something waits behind this button. */
    badge?: ReactNode;
  }> = [
    {
      label: "Settings",
      action: "open-settings",
      icon: "settings",
      onClick: () => void client.settings_open_window().catch(() => {}),
    },
    {
      label: "Workflows",
      action: "open-workflows",
      icon: "zap",
      onClick: () => drawer.open({ kind: "workflow_launcher", projectId }),
    },
    {
      label: "Context",
      action: "open-context",
      icon: "folder-plus",
      onClick: () =>
        drawer.open({ kind: "context_manager", projectId: projectId ?? "proj_workspace" }),
    },
    {
      label: "Extensions",
      action: "open-packages",
      icon: "blocks",
      onClick: () => drawer.open({ kind: "package_manager" }),
      badge: <ApprovalBadge packages />,
    },
  ];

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
          <BotRoster
            projectId={projectId}
            selectedBotId={botId}
            selectedSessionId={sessionId}
            groupActive={groupChat}
            onSelectBot={openBotChat}
            onSelectChat={openBotChat}
            onSelectGroup={() => setGroupChat(true)}
            onEditBot={(id) => drawer.open({ kind: "bot_editor", botId: id })}
          />
        </div>
        <footer className="dash-sidebar-footer">
          {footerActions.map((item) => (
            <button
              key={item.action}
              type="button"
              className="dash-tool-btn"
              data-action={item.action}
              title={item.label}
              aria-label={item.label}
              onClick={item.onClick}
            >
              <Icon name={item.icon} className="" />
              {item.badge}
            </button>
          ))}
        </footer>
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
          sessionId={groupChat ? undefined : sessionId}
          onSessionChange={(id) => {
            if (botId) setOpenChat({ projectId, botId, sessionId: id });
          }}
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
