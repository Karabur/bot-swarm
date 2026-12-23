import { useEffect, useEffectEvent, useRef, useState, type ReactNode } from "react";
import {
  ActiveSessionsRail,
  ApprovalBadge,
  ChatPane,
  CrewSidebar,
  Icon,
  NoProjectDetails,
  Overview,
  ProjectDetails,
  ProjectFilesView,
  TopicHeader,
  TopicPage,
  useCrewTopics,
  useDrawer,
  useSkinClient,
  useWorld,
  type BotId,
  type CrewPlace,
  type IconName,
  type ProjectId,
  type SelectedProjectFile,
  type SessionId,
  type WorldStore,
} from "@bot-swarm/skin-sdk";

/** The place the user opened while its Bot and Project still exist; else the Overview. */
function currentPlace(world: WorldStore, picked: CrewPlace): CrewPlace {
  const botId = "botId" in picked ? picked.botId : undefined;
  const projectId = "projectId" in picked ? picked.projectId : undefined;
  const exists =
    (!botId || world.getBots().some((b) => b.id === botId)) &&
    (!projectId || world.getProjects().some((p) => p.id === projectId));
  return exists ? picked : { kind: "overview" };
}

/**
 * The default skin: a native split view built only from Skin SDK components. Left: the crew and
 * the Projects, each with its topics. Center: the Overview, one topic, or a page of topics.
 * Right, closed until the user opens it: the Project of the open place and the Tasks.
 */
export function ClassicDashboard(): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const topics = useCrewTopics();
  const [picked, setPicked] = useState<CrewPlace>({ kind: "overview" });
  /** The place before Files: "Insert in chat" returns to it. */
  const [beforeFiles, setBeforeFiles] = useState<CrewPlace>({ kind: "overview" });
  const [pendingInsert, setPendingInsert] = useState<{ id: number; text: string } | null>(null);
  const insertCount = useRef(0);
  const [quickFiles, setQuickFiles] = useState<{ id: number; projectId: ProjectId } | null>(null);
  const [panelOpen, setPanelOpen] = useState(false);

  const place = currentPlace(world, picked);
  const projectId = "projectId" in place ? (place.projectId ?? undefined) : undefined;
  const botId = "botId" in place ? place.botId : undefined;

  const open = (next: CrewPlace): void => {
    if (next.kind === "files" && place.kind !== "files") setBeforeFiles(place);
    setPicked(next);
    // A path goes in one time: it must not go in again when its conversation opens again.
    setPendingInsert(null);
  };
  const openFiles = (id: ProjectId, file?: SelectedProjectFile): void =>
    open({
      kind: "files",
      projectId: id,
      file: file ?? (place.kind === "files" && place.projectId === id ? place.file : null),
    });
  const insertFilePath = (insertPath: string, fileProjectId: ProjectId): void => {
    // The path goes into the open conversation. From another place, open the last conversation,
    // or "Everyone" of the Project.
    if (place.kind !== "topic" && place.kind !== "everyone") {
      const last = currentPlace(world, beforeFiles);
      const back = last.kind === "topic" || last.kind === "everyone";
      open(place.kind === "files" && back ? last : { kind: "everyone", projectId: fileProjectId });
    }
    insertCount.current += 1;
    setPendingInsert({ id: insertCount.current, text: insertPath });
  };

  // ⌘P: the files of the open Project. ⌘0: its "Everyone". ⌘1..⌘9: the Bots, from the top.
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key.toLowerCase() === "p" || ev.key === "0") {
      const id = projectId ?? world.getProjects().at(0)?.id;
      if (!id) return;
      ev.preventDefault();
      if (ev.key === "0") open({ kind: "everyone", projectId: id });
      else setQuickFiles((prev) => ({ id: (prev?.id ?? 0) + 1, projectId: id }));
      return;
    }
    const index = Number(ev.key) - 1;
    const bot = index >= 0 && index < 9 ? world.getBots().at(index) : undefined;
    if (!bot) return;
    ev.preventDefault();
    open({ kind: "page", door: "bot", botId: bot.id });
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const taskCount = world.getSessions({ projectId, botId }).filter((s) => s.kind !== "chat").length;
  const panelLabel = panelOpen ? "Hide side panel" : "Show side panel";
  const inspectSession = (sessionId: SessionId): void =>
    drawer.open({ kind: "session_inspector", sessionId });
  const openContext = (id: ProjectId): void => drawer.open({ kind: "context_manager", projectId: id });
  const editBot = (id: BotId): void => drawer.open({ kind: "bot_editor", botId: id });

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

  let center: ReactNode;
  switch (place.kind) {
    case "overview":
      center = (
        <Overview topics={topics} onOpen={open} draft={place.draft} onInspectSession={inspectSession} />
      );
      break;
    case "page":
      center = (
        <TopicPage
          place={place}
          topics={topics}
          onOpen={open}
          onAboutBot={editBot}
          onAboutProject={() => setPanelOpen(true)}
        />
      );
      break;
    case "files":
      center = (
        <ProjectFilesView
          projectId={place.projectId}
          selectedFile={place.file}
          onSelectFile={(file) => setPicked({ ...place, file })}
          onManageContext={openContext}
          onInsertInChat={(path) => insertFilePath(path, place.projectId)}
          onOpenOtherProjectFile={openFiles}
        />
      );
      break;
    case "topic":
    case "everyone":
      center = (
        <ChatPane
          mode={place.kind === "topic" ? "dm" : "group"}
          projectId={place.projectId}
          botId={botId}
          sessionId={place.kind === "topic" ? place.sessionId : undefined}
          header={<TopicHeader place={place} topics={topics} onOpen={open} />}
          pendingInsert={pendingInsert}
          onSessionChange={(sessionId) => {
            if (place.kind === "topic") setPicked({ ...place, sessionId });
          }}
          onTaskSpawned={() => setPanelOpen(true)}
          onInspectSession={inspectSession}
          onOpenBotChat={(id, chatProject) =>
            open({ kind: "page", door: "bot", botId: id, projectId: chatProject })
          }
        />
      );
  }

  return (
    <div className="dash-shell">
      <aside className="dash-sidebar">
        <div className="dash-sidebar-scroll">
          <CrewSidebar
            topics={topics}
            place={place}
            onOpen={open}
            quickFiles={quickFiles}
            onInsertFilePath={(path, _file, id) => insertFilePath(path, id)}
            onManageContext={openContext}
            onCreateProject={() =>
              drawer.open({
                kind: "project_create",
                onCreated: (id) => open({ kind: "page", door: "project", projectId: id }),
              })
            }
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
            onClick={() => setPanelOpen(!panelOpen)}
          >
            <Icon name="panel-right" className="dash-pill-icon" />
            {taskCount > 0 && <span data-task-count={taskCount}>Tasks · {taskCount}</span>}
          </button>
        </div>
        {center}
      </main>

      <aside className="dash-side-panel" data-collapsed={!panelOpen} inert={!panelOpen}>
        {projectId ? (
          <ProjectDetails
            projectId={projectId}
            onManageContext={openContext}
            onOpenFiles={(id) => openFiles(id)}
            onDeleteProject={(id) => drawer.open({ kind: "project_delete", projectId: id })}
          />
        ) : (
          place.kind === "topic" && <NoProjectDetails />
        )}
        <ActiveSessionsRail projectId={projectId} botId={botId} onSelectSession={inspectSession} />
      </aside>
    </div>
  );
}
