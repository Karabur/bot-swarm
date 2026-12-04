// packages/bundled/skin-classic-dashboard/skin.ts
import {
  BsActiveSessionsRail,
  BsBotRoster,
  BsChatPane,
  BsDrawerHost,
  BsNodeProjectSwitcher,
  PROJECT_WORKSPACE_TOPIC,
  canonicalChannelId,
  createSkinSdk
} from "skin://sdk/index.js";
var ICON_SETTINGS = [
  [
    "path",
    {
      d: "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"
    }
  ],
  ["circle", { cx: "12", cy: "12", r: "3" }]
];
var ICON_WORKFLOWS = [
  ["polygon", { points: "13 2 3 14 12 14 11 22 21 10 12 10 13 2" }]
];
var ICON_CONTEXT = [
  [
    "path",
    { d: "M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" }
  ],
  ["line", { x1: "12", y1: "11", x2: "12", y2: "17" }],
  ["line", { x1: "9", y1: "14", x2: "15", y2: "14" }]
];
var ICON_EXTENSIONS = [
  ["rect", { x: "3", y: "3", width: "7", height: "7", rx: "1.5" }],
  ["rect", { x: "3", y: "14", width: "7", height: "7", rx: "1.5" }],
  ["rect", { x: "14", y: "14", width: "7", height: "7", rx: "1.5" }],
  ["line", { x1: "17.5", y1: "3.5", x2: "17.5", y2: "9.5" }],
  ["line", { x1: "14.5", y1: "6.5", x2: "20.5", y2: "6.5" }]
];
function createIcon(shapes) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  for (const [tag, attrs] of shapes) {
    const node = document.createElementNS(ns, tag);
    for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
    svg.appendChild(node);
  }
  return svg;
}
function mountClassicDashboard(container, opts) {
  const sdk = opts?.sdk ?? createSkinSdk();
  const { store, client, drawer } = sdk;
  let activeProjectId = store.getProjects()[0]?.id;
  let activeBotId = store.getBots(activeProjectId)[0]?.id ?? "bot_main";
  let tasksPinnedOpen = null;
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
  const drawerHost = drawer.host instanceof BsDrawerHost ? drawer.host : new BsDrawerHost();
  drawerHost.store = store;
  drawerHost.client = client;
  const sidebar = document.createElement("aside");
  sidebar.className = "dash-sidebar";
  const sidebarScroll = document.createElement("div");
  sidebarScroll.className = "dash-sidebar-scroll";
  sidebarScroll.append(switcher, roster);
  const sidebarFooter = document.createElement("footer");
  sidebarFooter.className = "dash-sidebar-footer";
  const makeFooterBtn = (label, action, icon, onClick) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "dash-tool-btn";
    btn.dataset.action = action;
    btn.title = label;
    btn.setAttribute("aria-label", label);
    btn.appendChild(createIcon(icon));
    btn.addEventListener("click", onClick);
    return btn;
  };
  sidebarFooter.append(
    makeFooterBtn("Settings", "open-settings", ICON_SETTINGS, () => {
      void client.settings_open_window().catch(() => {
      });
    }),
    makeFooterBtn("Workflows", "open-workflows", ICON_WORKFLOWS, () => {
      drawer.openWorkflowLauncher(activeProjectId);
    }),
    makeFooterBtn("Context", "open-context", ICON_CONTEXT, () => {
      drawer.openContextManager(activeProjectId ?? "proj_workspace");
    }),
    makeFooterBtn("Extensions", "open-packages", ICON_EXTENSIONS, () => {
      drawer.openPackageManager();
    })
  );
  sidebar.append(sidebarScroll, sidebarFooter);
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
  const tasksDrawer = document.createElement("aside");
  tasksDrawer.className = "dash-tasks-drawer";
  tasksDrawer.appendChild(sessionsRail);
  const syncTasksDrawer = () => {
    const bgTasks = store.getSessions({ projectId: activeProjectId }).filter((s) => s.kind !== "chat");
    const shouldShow = tasksPinnedOpen !== null ? tasksPinnedOpen : bgTasks.length > 0;
    tasksDrawer.dataset.collapsed = String(!shouldShow);
    tasksToggleBtn.dataset.active = String(shouldShow);
    tasksToggleBtn.textContent = bgTasks.length > 0 ? `Tasks \xB7 ${bgTasks.length}` : "Tasks";
  };
  tasksToggleBtn.addEventListener("click", () => {
    const currentlyCollapsed = tasksDrawer.dataset.collapsed === "true";
    tasksPinnedOpen = currentlyCollapsed;
    syncTasksDrawer();
  });
  shell.append(sidebar, stage, tasksDrawer);
  container.replaceChildren(shell, drawerHost);
  switcher.addEventListener("bs-project-select", (ev) => {
    const detail = ev.detail;
    activeProjectId = detail.projectId;
    roster.projectId = activeProjectId;
    chat.projectId = activeProjectId;
    sessionsRail.projectId = activeProjectId;
    syncTasksDrawer();
    chat.focusInput();
  });
  roster.addEventListener("bs-group-select", (ev) => {
    const detail = ev.detail;
    chat.mode = "group";
    chat.channelId = detail?.channelId ?? canonicalChannelId(PROJECT_WORKSPACE_TOPIC, activeProjectId);
    chat.focusInput();
  });
  roster.addEventListener("bs-bot-select", (ev) => {
    const detail = ev.detail;
    activeBotId = detail.botId;
    chat.mode = "dm";
    chat.botId = activeBotId;
    chat.focusInput();
  });
  roster.addEventListener("bs-bot-edit", (ev) => {
    const detail = ev.detail;
    activeBotId = detail.botId;
    drawer.openBotEditor(detail.botId);
  });
  chat.addEventListener("bs-task-spawned", () => {
    tasksPinnedOpen = true;
    syncTasksDrawer();
  });
  sessionsRail.addEventListener("bs-session-select", (ev) => {
    const detail = ev.detail;
    drawer.openSessionInspector(detail.sessionId);
  });
  chat.addEventListener("bs-inspect-session", (ev) => {
    const detail = ev.detail;
    drawer.openSessionInspector(detail.sessionId);
  });
  window.addEventListener("keydown", (ev) => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      ev.preventDefault();
      roster.groupActive = true;
      chat.mode = "group";
      chat.channelId = canonicalChannelId(PROJECT_WORKSPACE_TOPIC, activeProjectId);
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
export {
  mountClassicDashboard
};
