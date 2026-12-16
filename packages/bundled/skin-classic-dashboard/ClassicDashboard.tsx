import { useEffect, useEffectEvent, useState, type ReactNode } from "react";
import {
  ActiveSessionsRail,
  ApprovalBadge,
  BotRoster,
  ChatPane,
  Icon,
  NewChatBar,
  NoProjectDetails,
  ProjectDetails,
  ProjectList,
  botWorksInProject,
  useDrawer,
  useSkinClient,
  useWorld,
  type BotId,
  type IconName,
  type ProjectId,
  type SessionId,
  type WorldBot,
  type WorldStore,
} from "@bot-swarm/skin-sdk";

/** What the center shows: a Project's group chat, or a direct chat of a Bot in a Project. */
type View =
  | { kind: "group"; projectId: ProjectId }
  | {
      kind: "dm";
      botId: BotId;
      /** The chat's Project; `null` for a chat outside any Project. */
      projectId: ProjectId | null;
      /** The chat; without it the pane shows the Bot's most recent chat in the Project. */
      sessionId?: SessionId;
    };

/** The first Project a Bot works in, from the ones the sidebar lists. */
function homeProject(world: WorldStore, bot: WorldBot): ProjectId | null {
  return world.getProjects().find((p) => botWorksInProject(bot, p.id))?.id ?? null;
}

/**
 * The Bots in sidebar order: the coordinator (Crewmate, shown at the top whatever the focus),
 * then the Bots of the focused Project, or all of them.
 */
function sidebarBots(world: WorldStore, focusId: ProjectId | undefined): WorldBot[] {
  const coordinators = world.getBots().filter((b) => b.coordinator === true);
  return [...coordinators, ...world.getBots(focusId).filter((b) => b.coordinator !== true)];
}

/**
 * The view the user picked while its Project and Bot still exist; else the first Bot (of the
 * focused Project) in its Project, else the group chat of the focused or first Project.
 */
function currentView(
  world: WorldStore,
  picked: View | undefined,
  focusId: ProjectId | undefined,
): View | undefined {
  const projectIds = new Set(world.getProjects().map((p) => p.id));
  if (picked?.kind === "group" && projectIds.has(picked.projectId)) return picked;
  if (
    picked?.kind === "dm" &&
    world.getBots().some((b) => b.id === picked.botId) &&
    (picked.projectId === null || projectIds.has(picked.projectId))
  ) {
    return picked;
  }
  const bot = world.getBots(focusId).at(0);
  if (bot) return { kind: "dm", botId: bot.id, projectId: focusId ?? homeProject(world, bot) };
  const projectId = focusId ?? world.getProjects().at(0)?.id;
  return projectId ? { kind: "group", projectId } : undefined;
}

/**
 * The default skin: a native split view built only from Skin SDK components. Left: a "new
 * chat" button and a search box, the coordinator Bot (Crewmate), then Projects and the other
 * Bots with their chats. Center: the conversation. Right: the Project of the open chat (or,
 * for a chat without a Project, the default folder it runs in) and the background Tasks.
 */
export function ClassicDashboard(): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const [picked, setPicked] = useState<View>();
  const [focusPick, setFocusPick] = useState<ProjectId>();
  // null: the side panel shows itself when there is a Project or a Task to show.
  const [panelPinnedOpen, setPanelPinnedOpen] = useState<boolean | null>(null);

  const focusId = world.getProjects().some((p) => p.id === focusPick) ? focusPick : undefined;
  const view = currentView(world, picked, focusId);
  const projectId = view?.projectId ?? undefined;
  const dm = view?.kind === "dm" ? view : undefined;

  const openChat = (botId: BotId, sessionId: SessionId | undefined, chatProject: ProjectId | null): void =>
    setPicked({ kind: "dm", botId, projectId: chatProject, sessionId });
  const openGroup = (id: ProjectId): void => setPicked({ kind: "group", projectId: id });

  // Global shortcuts: ⌘0 opens the group chat of the open Project, ⌘1..⌘9 open Bots by sidebar
  // position (their most recent chat in the open or focused Project, else in their own).
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      const id = projectId ?? focusId ?? world.getProjects().at(0)?.id;
      if (!id) return;
      ev.preventDefault();
      openGroup(id);
      return;
    }
    const index = Number(ev.key) - 1;
    const bot = index >= 0 && index < 9 ? sidebarBots(world, focusId).at(index) : undefined;
    if (!bot) return;
    ev.preventDefault();
    const inProject = [focusId, projectId].find((id) => id && botWorksInProject(bot, id));
    openChat(bot.id, undefined, inProject ?? homeProject(world, bot));
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const tasksBotId = dm?.botId;
  const taskCount = world
    .getSessions({ projectId, botId: tasksBotId })
    .filter((session) => session.kind !== "chat").length;
  const panelOpen = panelPinnedOpen ?? (projectId !== undefined || taskCount > 0);
  const panelLabel = panelOpen ? "Hide side panel" : "Show side panel";
  const inspectSession = (sessionId: string): void =>
    drawer.open({ kind: "session_inspector", sessionId });
  const openContext = (id: ProjectId): void => drawer.open({ kind: "context_manager", projectId: id });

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
      onClick: () => openContext(projectId ?? "proj_workspace"),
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
          <NewChatBar onOpenChat={(botId, chatProject, sessionId) => openChat(botId, sessionId, chatProject)} />
          <BotRoster
            coordinator="only"
            selectedBotId={dm?.botId}
            selectedSessionId={dm?.sessionId}
            onSelectChat={openChat}
            onEditBot={(id) => drawer.open({ kind: "bot_editor", botId: id })}
          />
          <ProjectList
            selectedProjectId={view?.kind === "group" ? view.projectId : undefined}
            focusedProjectId={focusId}
            onSelectProject={openGroup}
            onFocusProject={setFocusPick}
            onOpenChat={(botId, chatProject, sessionId) => openChat(botId, sessionId, chatProject)}
            onCreateProject={() => drawer.open({ kind: "project_create", onCreated: openGroup })}
          />
          <BotRoster
            coordinator="omit"
            focusProjectId={focusId}
            selectedBotId={dm?.botId}
            selectedSessionId={dm?.sessionId}
            onSelectChat={openChat}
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
            data-action="toggle-side-panel"
            data-active={panelOpen}
            title={panelLabel}
            aria-label={panelLabel}
            aria-pressed={panelOpen}
            onClick={() => setPanelPinnedOpen(!panelOpen)}
          >
            <Icon name="panel-right" className="dash-pill-icon" />
            {taskCount > 0 && <span data-task-count={taskCount}>Tasks · {taskCount}</span>}
          </button>
        </div>
        <ChatPane
          mode={view?.kind === "group" ? "group" : "dm"}
          projectId={projectId}
          botId={dm?.botId}
          sessionId={dm?.sessionId}
          onSessionChange={(id) => {
            if (dm) setPicked({ ...dm, sessionId: id });
          }}
          onTaskSpawned={() => setPanelPinnedOpen(true)}
          onInspectSession={inspectSession}
          onOpenBotChat={(botId, chatProject) => openChat(botId, undefined, chatProject)}
        />
      </main>

      <aside className="dash-side-panel" data-collapsed={!panelOpen}>
        {dm?.projectId === null ? (
          <NoProjectDetails />
        ) : (
          <ProjectDetails projectId={projectId} onManageContext={openContext} />
        )}
        <ActiveSessionsRail
          projectId={projectId}
          botId={tasksBotId}
          onSelectSession={inspectSession}
        />
      </aside>
    </div>
  );
}
