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
  ProjectFilesView,
  ProjectList,
  botWorksInProject,
  useDrawer,
  useSkinClient,
  useWorld,
  type BotId,
  type IconName,
  type ProjectId,
  type SelectedProjectFile,
  type SessionId,
  type WorldBot,
  type WorldStore,
} from "@bot-swarm/skin-sdk";

/** What the center shows: a Project's group chat, a direct chat of a Bot, or a Project's Files space. */
type ChatView =
  | { kind: "group"; projectId: ProjectId }
  | {
      kind: "dm";
      botId: BotId;
      /** The chat's Project; `null` for a chat outside any Project. */
      projectId: ProjectId | null;
      /** The chat; without it the pane shows the Bot's most recent chat in the Project. */
      sessionId?: SessionId;
    };

type View =
  | ChatView
  | {
      kind: "files";
      projectId: ProjectId;
      file?: SelectedProjectFile | null;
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
  if (picked?.kind === "files" && projectIds.has(picked.projectId)) return picked;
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
  const [lastChat, setLastChat] = useState<ChatView>();
  const [focusPick, setFocusPick] = useState<ProjectId>();
  const [pendingInsert, setPendingInsert] = useState<{ id: number; text: string } | null>(null);
  const [quickNavRequest, setQuickNavRequest] = useState<{
    id: number;
    projectId: ProjectId;
  } | null>(null);
  // null: the side panel shows itself when there is a Project or a Task to show.
  const [panelPinnedOpen, setPanelPinnedOpen] = useState<boolean | null>(null);

  const focusId = world.getProjects().some((p) => p.id === focusPick) ? focusPick : undefined;
  const view = currentView(world, picked, focusId);
  const projectId = view?.projectId ?? undefined;
  const dm = view?.kind === "dm" ? view : undefined;

  const openChat = (
    botId: BotId,
    sessionId: SessionId | undefined,
    chatProject: ProjectId | null,
  ): void => {
    const next: ChatView = { kind: "dm", botId, projectId: chatProject, sessionId };
    setLastChat(next);
    setPicked(next);
  };
  const openGroup = (id: ProjectId): void => {
    const next: ChatView = { kind: "group", projectId: id };
    setLastChat(next);
    setPicked(next);
  };
  const openFiles = (id: ProjectId, file?: SelectedProjectFile): void => {
    if (view && view.kind !== "files") setLastChat(view);
    setPicked((prev) => ({
      kind: "files",
      projectId: id,
      file: file ?? (prev?.kind === "files" && prev.projectId === id ? prev.file : null),
    }));
  };
  const insertFilePath = (insertPath: string, fallbackProjectId?: ProjectId): void => {
    // If currently in Files view, return to the last active chat (or the Project's group chat)
    // so the path lands directly in a visible composer. When already in a chat, stay put!
    if (view?.kind === "files") {
      const targetProject = fallbackProjectId ?? view.projectId;
      const validLastChat =
        lastChat &&
        (lastChat.projectId === null ||
          world.getProjects().some((p) => p.id === lastChat.projectId))
          ? lastChat
          : undefined;
      const targetChat = validLastChat ?? { kind: "group", projectId: targetProject };
      setPicked(targetChat);
    }
    setPendingInsert((prev) => ({ id: (prev?.id ?? 0) + 1, text: insertPath }));
  };

  // Global shortcuts: ⌘P opens the Quick Nav files popup for the open/focused Project without
  // leaving the current chat; ⌘0 opens the group chat; ⌘1..⌘9 open Bots by sidebar position.
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key.toLowerCase() === "p") {
      const id = projectId ?? focusId ?? world.getProjects().at(0)?.id;
      if (!id) return;
      ev.preventDefault();
      setQuickNavRequest((prev) => ({ id: (prev?.id ?? 0) + 1, projectId: id }));
      return;
    }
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
  // In the Files space the file tree already occupies a pane, so give the reader the full width
  // unless the user pinned the right panel open.
  const panelOpen =
    panelPinnedOpen ?? (view?.kind !== "files" && (projectId !== undefined || taskCount > 0));
  const panelLabel = panelOpen ? "Hide side panel" : "Show side panel";
  const inspectSession = (sessionId: string): void =>
    drawer.open({ kind: "session_inspector", sessionId });
  const openContext = (id: ProjectId): void => drawer.open({ kind: "context_manager", projectId: id });
  const openDeleteProject = (id: ProjectId): void =>
    drawer.open({ kind: "project_delete", projectId: id });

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
            selectedFilesProjectId={view?.kind === "files" ? view.projectId : undefined}
            selectedBotId={dm?.botId}
            selectedSessionId={dm?.sessionId}
            focusedProjectId={focusId}
            quickNavRequest={quickNavRequest}
            onSelectProject={openGroup}
            onOpenFiles={openFiles}
            onInsertFilePath={(path, _file, pid) => insertFilePath(path, pid)}
            onManageContext={openContext}
            onFocusProject={setFocusPick}
            onOpenChat={(botId, chatProject, sessionId) => openChat(botId, sessionId, chatProject)}
            onCreateProject={() => drawer.open({ kind: "project_create", onCreated: openGroup })}
            onDeleteProject={openDeleteProject}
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
        {view?.kind === "files" ? (
          <ProjectFilesView
            projectId={view.projectId}
            selectedFile={view.file}
            onSelectFile={(file) =>
              setPicked((prev) =>
                prev?.kind === "files" ? { ...prev, file } : prev,
              )
            }
            onManageContext={openContext}
            onInsertInChat={(path) => insertFilePath(path, view.projectId)}
            onOpenOtherProjectFile={(pid, file) => openFiles(pid, file)}
          />
        ) : (
          <ChatPane
            mode={view?.kind === "group" ? "group" : "dm"}
            projectId={projectId}
            botId={dm?.botId}
            sessionId={dm?.sessionId}
            pendingInsert={pendingInsert}
            onSessionChange={(id) => {
              if (dm) setPicked({ ...dm, sessionId: id });
            }}
            onTaskSpawned={() => setPanelPinnedOpen(true)}
            onInspectSession={inspectSession}
            onOpenBotChat={(botId, chatProject) => openChat(botId, undefined, chatProject)}
          />
        )}
      </main>

      <aside className="dash-side-panel" data-collapsed={!panelOpen}>
        {dm?.projectId === null ? (
          <NoProjectDetails />
        ) : (
          <ProjectDetails
            projectId={projectId}
            onManageContext={openContext}
            onOpenFiles={(id) => openFiles(id)}
            onDeleteProject={openDeleteProject}
          />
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
