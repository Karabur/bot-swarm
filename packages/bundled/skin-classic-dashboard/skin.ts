import {
  BsActiveSessionsRail,
  BsBotRoster,
  BsChatPane,
  BsDrawerHost,
  BsNodeProjectSwitcher,
  createSkinSdk,
  type SkinSdkHandle,
} from "@bot-swarm/skin-sdk";

export interface ClassicDashboardOptions {
  sdk?: SkinSdkHandle;
  autoConnect?: boolean;
}

/** Mounts the default Classic Dashboard composed 100% from `@bot-swarm/skin-sdk`. */
export function mountClassicDashboard(
  container: HTMLElement,
  opts?: ClassicDashboardOptions,
): SkinSdkHandle {
  const sdk = opts?.sdk ?? createSkinSdk();
  const { store, client, drawer } = sdk;

  let activeProjectId = store.getProjects()[0]?.id;
  let activeBotId = store.getBots(activeProjectId)[0]?.id ?? "bot_main";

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

  const topbar = document.createElement("header");
  topbar.className = "dash-topbar";
  const brand = document.createElement("div");
  brand.className = "dash-brand";
  brand.textContent = "Bot Swarm · Classic Dashboard";
  topbar.appendChild(brand);

  const actions = document.createElement("div");
  actions.className = "dash-actions";
  const addAction = (label: string, testId: string, onClick: () => void): void => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "dash-btn";
    btn.textContent = label;
    btn.dataset.action = testId;
    btn.addEventListener("click", onClick);
    actions.appendChild(btn);
  };

  addAction("Toggle Group Chat", "toggle-chat-mode", () => {
    chat.mode = chat.mode === "dm" ? "group" : "dm";
  });
  addAction("Workflows", "open-workflows", () => {
    drawer.openWorkflowLauncher(activeProjectId);
  });
  addAction("Context Mounts", "open-context", () => {
    drawer.openContextManager(activeProjectId ?? "proj_default");
  });
  addAction("Bot Editor", "open-bot-editor", () => {
    drawer.openBotEditor(activeBotId);
  });
  addAction("Packages", "open-packages", () => {
    drawer.openPackageManager();
  });
  topbar.appendChild(actions);

  const grid = document.createElement("main");
  grid.className = "dash-grid";
  const leftCol = document.createElement("section");
  leftCol.className = "dash-col";
  leftCol.append(switcher, roster);

  const centerCol = document.createElement("section");
  centerCol.className = "dash-col";
  centerCol.append(chat);

  const rightCol = document.createElement("section");
  rightCol.className = "dash-col";
  rightCol.append(sessionsRail);

  grid.append(leftCol, centerCol, rightCol);
  shell.append(topbar, grid, drawerHost);
  container.replaceChildren(shell);

  switcher.addEventListener("bs-project-select", (ev) => {
    const detail = (ev as CustomEvent<{ projectId: string }>).detail;
    activeProjectId = detail.projectId;
    roster.projectId = activeProjectId;
    chat.projectId = activeProjectId;
    sessionsRail.projectId = activeProjectId;
  });

  roster.addEventListener("bs-bot-select", (ev) => {
    const detail = (ev as CustomEvent<{ botId: string }>).detail;
    activeBotId = detail.botId;
    chat.mode = "dm";
    chat.botId = activeBotId;
  });

  sessionsRail.addEventListener("bs-session-select", (ev) => {
    const detail = (ev as CustomEvent<{ sessionId: string }>).detail;
    drawer.openSessionInspector(detail.sessionId);
  });

  chat.addEventListener("bs-inspect-session", (ev) => {
    const detail = (ev as CustomEvent<{ sessionId: string }>).detail;
    drawer.openSessionInspector(detail.sessionId);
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
  });

  if (opts?.autoConnect !== false) {
    void store.connect();
  }
  return sdk;
}

if (typeof document !== "undefined") {
  const root = document.getElementById("app");
  if (root) {
    mountClassicDashboard(root);
  }
}
