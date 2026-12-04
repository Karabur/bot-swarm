import {
  BsActiveSessionsRail,
  BsBotRoster,
  BsChatPane,
  BsDrawerHost,
  BsNodeProjectSwitcher,
  PROJECT_WORKSPACE_TOPIC,
  canonicalChannelId,
  createSkinSdk,
  icon,
  type IconName,
  type SkinSdkHandle,
} from "@bot-swarm/skin-sdk";

export interface ClassicDashboardOptions {
  sdk?: SkinSdkHandle;
  autoConnect?: boolean;
}

/** Mounts the lean, native split-view Classic Dashboard composed 100% from `@bot-swarm/skin-sdk`. */
export function mountClassicDashboard(
  container: HTMLElement,
  opts?: ClassicDashboardOptions,
): SkinSdkHandle {
  const sdk = opts?.sdk ?? createSkinSdk();
  const { store, client, drawer } = sdk;

  let activeProjectId = store.getProjects()[0]?.id;
  let activeBotId = store.getBots(activeProjectId)[0]?.id ?? "bot_main";
  let tasksPinnedOpen: boolean | null = null; // null = auto-open when tasks > 0

  const shell = document.createElement("div");
  shell.className = "dash-shell";

  const switcher = new BsNodeProjectSwitcher();
  switcher.store = store;
  switcher.client = client;
  switcher.selectedProjectId = activeProjectId;

  const roster = new BsBotRoster();
  roster.store = store;
  roster.client = client;
  roster.projectId = activeProjectId;
  roster.selectedBotId = activeBotId;

  const chat = new BsChatPane();
  chat.store = store;
  chat.client = client;
  chat.mode = "dm";
  chat.projectId = activeProjectId;
  chat.botId = activeBotId;

  const sessionsRail = new BsActiveSessionsRail();
  sessionsRail.store = store;
  sessionsRail.client = client;
  sessionsRail.projectId = activeProjectId;

  const drawerHost =
    drawer.host instanceof BsDrawerHost ? drawer.host : new BsDrawerHost();
  drawerHost.store = store;
  drawerHost.client = client;

  // Left Sidebar: Workspace + Channels/Agents + quiet utility footer
  const sidebar = document.createElement("aside");
  sidebar.className = "dash-sidebar";

  const sidebarScroll = document.createElement("div");
  sidebarScroll.className = "dash-sidebar-scroll";
  sidebarScroll.append(switcher, roster);

  const sidebarFooter = document.createElement("footer");
  sidebarFooter.className = "dash-sidebar-footer";

  /** An icon-only footer button. The label is its tooltip and its accessible name. */
  const makeFooterBtn = (
    label: string,
    action: string,
    iconName: IconName,
    onClick: () => void,
  ): HTMLButtonElement => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "dash-tool-btn";
    btn.dataset.action = action;
    btn.title = label;
    btn.setAttribute("aria-label", label);
    btn.appendChild(icon(iconName, ""));
    btn.addEventListener("click", onClick);
    return btn;
  };

  // A Bot's soul is edited from the pencil button on its roster row, not from here.
  sidebarFooter.append(
    makeFooterBtn("Settings", "open-settings", "settings", () => {
      void client.settings_open_window().catch(() => {});
    }),
    makeFooterBtn("Workflows", "open-workflows", "zap", () => {
      drawer.openWorkflowLauncher(activeProjectId);
    }),
    makeFooterBtn("Context", "open-context", "folder-plus", () => {
      drawer.openContextManager(activeProjectId ?? "proj_workspace");
    }),
    makeFooterBtn("Extensions", "open-packages", "blocks", () => {
      drawer.openPackageManager();
    }),
  );

  sidebar.append(sidebarScroll, sidebarFooter);

  // Center Stage: Full-height conversation + top-right contextual Tasks pill
  const stage = document.createElement("main");
  stage.className = "dash-stage";

  const stageActions = document.createElement("div");
  stageActions.className = "dash-stage-actions";

  const tasksToggleBtn = document.createElement("button");
  tasksToggleBtn.type = "button";
  tasksToggleBtn.className = "dash-pill-btn";
  tasksToggleBtn.dataset.action = "toggle-tasks-rail";

  stageActions.appendChild(tasksToggleBtn);
  stage.append(stageActions, chat);

  // Right Progressive-Disclosure Tasks Rail (collapses cleanly when 0 tasks exist)
  const tasksDrawer = document.createElement("aside");
  tasksDrawer.className = "dash-tasks-drawer";
  tasksDrawer.appendChild(sessionsRail);

  /** In a Bot's chat the Tasks rail lists that Bot's tasks; in the group chat, the Project's. */
  const tasksBotId = (): string | undefined =>
    chat.mode === "dm" ? activeBotId : undefined;

  const syncTasksDrawer = (): void => {
    sessionsRail.botId = tasksBotId();
    const bgTasks = store
      .getSessions({ projectId: activeProjectId, botId: tasksBotId() })
      .filter((s) => s.kind !== "chat");
    const shouldShow =
      tasksPinnedOpen !== null ? tasksPinnedOpen : bgTasks.length > 0;
    tasksDrawer.dataset.collapsed = String(!shouldShow);
    tasksToggleBtn.dataset.active = String(shouldShow);
    tasksToggleBtn.textContent =
      bgTasks.length > 0 ? `Tasks · ${bgTasks.length}` : "Tasks";
  };

  tasksToggleBtn.addEventListener("click", () => {
    const currentlyCollapsed = tasksDrawer.dataset.collapsed === "true";
    tasksPinnedOpen = currentlyCollapsed;
    syncTasksDrawer();
  });

  shell.append(sidebar, stage, tasksDrawer);
  // The drawer host stays outside the 3-column grid: as a 4th grid item it wrapped into a
  // second row that took part of the window height and left the panes short.
  container.replaceChildren(shell, drawerHost);

  // Wire seamless 1-click interactions
  switcher.addEventListener("bs-project-create-request", (ev) => {
    ev.preventDefault();
    const dialog = drawer.openProjectCreator();
    dialog.addEventListener("bs-project-created", (created) => {
      const { projectId } = (created as CustomEvent<{ projectId: string }>).detail;
      switcher.selectedProjectId = projectId;
      switcher.dispatchEvent(
        new CustomEvent("bs-project-select", { detail: { projectId } }),
      );
    });
  });

  switcher.addEventListener("bs-project-select", (ev) => {
    const detail = (ev as CustomEvent<{ projectId: string }>).detail;
    activeProjectId = detail.projectId;
    roster.projectId = activeProjectId;
    chat.projectId = activeProjectId;
    sessionsRail.projectId = activeProjectId;
    syncTasksDrawer();
    chat.focusInput();
  });

  roster.addEventListener("bs-group-select", (ev) => {
    const detail = (ev as CustomEvent<{ channelId?: string }>).detail;
    chat.mode = "group";
    chat.channelId =
      detail?.channelId ?? canonicalChannelId(PROJECT_WORKSPACE_TOPIC, activeProjectId);
    syncTasksDrawer();
    chat.focusInput();
  });

  roster.addEventListener("bs-bot-select", (ev) => {
    const detail = (ev as CustomEvent<{ botId: string }>).detail;
    activeBotId = detail.botId;
    chat.mode = "dm";
    chat.botId = activeBotId;
    syncTasksDrawer();
    chat.focusInput();
  });

  roster.addEventListener("bs-bot-edit", (ev) => {
    const detail = (ev as CustomEvent<{ botId: string }>).detail;
    activeBotId = detail.botId;
    drawer.openBotEditor(detail.botId);
  });

  chat.addEventListener("bs-task-spawned", () => {
    tasksPinnedOpen = true;
    syncTasksDrawer();
  });

  sessionsRail.addEventListener("bs-session-select", (ev) => {
    const detail = (ev as CustomEvent<{ sessionId: string }>).detail;
    drawer.openSessionInspector(detail.sessionId);
  });

  chat.addEventListener("bs-inspect-session", (ev) => {
    const detail = (ev as CustomEvent<{ sessionId: string }>).detail;
    drawer.openSessionInspector(detail.sessionId);
  });

  // Global macOS keyboard shortcuts: ⌘0 -> #workspace, ⌘1..⌘9 -> Bots 1..9
  window.addEventListener("keydown", (ev) => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      ev.preventDefault();
      roster.groupActive = true;
      chat.mode = "group";
      chat.channelId = canonicalChannelId(PROJECT_WORKSPACE_TOPIC, activeProjectId);
      syncTasksDrawer();
      chat.focusInput();
      return;
    }
    const idx = Number(ev.key) - 1;
    if (idx >= 0 && idx < 9) {
      const bots = store.getBots(activeProjectId);
      const target = bots[idx];
      if (target) {
        ev.preventDefault();
        activeBotId = target.id;
        roster.selectedBotId = activeBotId;
        chat.mode = "dm";
        chat.botId = activeBotId;
        syncTasksDrawer();
        chat.focusInput();
      }
    }
  });

  store.subscribe(() => {
    const projects = store.getProjects();
    if (!activeProjectId && projects.length > 0) {
      activeProjectId = projects[0].id;
      switcher.selectedProjectId = activeProjectId;
      roster.projectId = activeProjectId;
      chat.projectId = activeProjectId;
      sessionsRail.projectId = activeProjectId;
    }
    const bots = store.getBots(activeProjectId);
    if (bots.length > 0 && !bots.some((b) => b.id === activeBotId)) {
      activeBotId = bots[0].id;
      roster.selectedBotId = activeBotId;
      chat.botId = activeBotId;
    }
    syncTasksDrawer();
  });

  syncTasksDrawer();

  if (opts?.autoConnect !== false) {
    void store.connect().then(() => {
      chat.focusInput();
    });
  }
  return sdk;
}

if (typeof document !== "undefined") {
  const root = document.getElementById("app");
  if (root) {
    mountClassicDashboard(root);
  }
}
