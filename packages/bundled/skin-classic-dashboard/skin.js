// skin.tsx
import { mountSkin } from "skin://sdk/index.js";

// ClassicDashboard.tsx
import { useEffect, useEffectEvent, useState } from "skin://sdk/react.js";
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
  useWorld
} from "skin://sdk/index.js";
import { jsx, jsxs } from "skin://sdk/jsx-runtime.js";
function homeProject(world, bot) {
  return world.getProjects().find((p) => botWorksInProject(bot, p.id))?.id ?? null;
}
function sidebarBots(world, focusId) {
  const coordinators = world.getBots().filter((b) => b.coordinator === true);
  return [...coordinators, ...world.getBots(focusId).filter((b) => b.coordinator !== true)];
}
function currentView(world, picked, focusId) {
  const projectIds = new Set(world.getProjects().map((p) => p.id));
  if (picked?.kind === "group" && projectIds.has(picked.projectId)) return picked;
  if (picked?.kind === "dm" && world.getBots().some((b) => b.id === picked.botId) && (picked.projectId === null || projectIds.has(picked.projectId))) {
    return picked;
  }
  const bot = world.getBots(focusId).at(0);
  if (bot) return { kind: "dm", botId: bot.id, projectId: focusId ?? homeProject(world, bot) };
  const projectId = focusId ?? world.getProjects().at(0)?.id;
  return projectId ? { kind: "group", projectId } : void 0;
}
function ClassicDashboard() {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const [picked, setPicked] = useState();
  const [focusPick, setFocusPick] = useState();
  const [panelPinnedOpen, setPanelPinnedOpen] = useState(null);
  const focusId = world.getProjects().some((p) => p.id === focusPick) ? focusPick : void 0;
  const view = currentView(world, picked, focusId);
  const projectId = view?.projectId ?? void 0;
  const dm = view?.kind === "dm" ? view : void 0;
  const openChat = (botId, sessionId, chatProject) => setPicked({ kind: "dm", botId, projectId: chatProject, sessionId });
  const openGroup = (id) => setPicked({ kind: "group", projectId: id });
  const onKeyDown = useEffectEvent((ev) => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      const id = projectId ?? focusId ?? world.getProjects().at(0)?.id;
      if (!id) return;
      ev.preventDefault();
      openGroup(id);
      return;
    }
    const index = Number(ev.key) - 1;
    const bot = index >= 0 && index < 9 ? sidebarBots(world, focusId).at(index) : void 0;
    if (!bot) return;
    ev.preventDefault();
    const inProject = [focusId, projectId].find((id) => id && botWorksInProject(bot, id));
    openChat(bot.id, void 0, inProject ?? homeProject(world, bot));
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
  const tasksBotId = dm?.botId;
  const taskCount = world.getSessions({ projectId, botId: tasksBotId }).filter((session) => session.kind !== "chat").length;
  const panelOpen = panelPinnedOpen ?? (projectId !== void 0 || taskCount > 0);
  const panelLabel = panelOpen ? "Hide side panel" : "Show side panel";
  const inspectSession = (sessionId) => drawer.open({ kind: "session_inspector", sessionId });
  const openContext = (id) => drawer.open({ kind: "context_manager", projectId: id });
  const footerActions = [
    {
      label: "Settings",
      action: "open-settings",
      icon: "settings",
      onClick: () => void client.settings_open_window().catch(() => {
      })
    },
    {
      label: "Workflows",
      action: "open-workflows",
      icon: "zap",
      onClick: () => drawer.open({ kind: "workflow_launcher", projectId })
    },
    {
      label: "Context",
      action: "open-context",
      icon: "folder-plus",
      onClick: () => openContext(projectId ?? "proj_workspace")
    },
    {
      label: "Extensions",
      action: "open-packages",
      icon: "blocks",
      onClick: () => drawer.open({ kind: "package_manager" }),
      badge: /* @__PURE__ */ jsx(ApprovalBadge, { packages: true })
    }
  ];
  return /* @__PURE__ */ jsxs("div", { className: "dash-shell", children: [
    /* @__PURE__ */ jsxs("aside", { className: "dash-sidebar", children: [
      /* @__PURE__ */ jsxs("div", { className: "dash-sidebar-scroll", children: [
        /* @__PURE__ */ jsx(NewChatBar, { onOpenChat: (botId, chatProject, sessionId) => openChat(botId, sessionId, chatProject) }),
        /* @__PURE__ */ jsx(
          BotRoster,
          {
            coordinator: "only",
            selectedBotId: dm?.botId,
            selectedSessionId: dm?.sessionId,
            onSelectChat: openChat,
            onEditBot: (id) => drawer.open({ kind: "bot_editor", botId: id })
          }
        ),
        /* @__PURE__ */ jsx(
          ProjectList,
          {
            selectedProjectId: view?.kind === "group" ? view.projectId : void 0,
            focusedProjectId: focusId,
            onSelectProject: openGroup,
            onFocusProject: setFocusPick,
            onOpenChat: (botId, chatProject, sessionId) => openChat(botId, sessionId, chatProject),
            onCreateProject: () => drawer.open({ kind: "project_create", onCreated: openGroup })
          }
        ),
        /* @__PURE__ */ jsx(
          BotRoster,
          {
            coordinator: "omit",
            focusProjectId: focusId,
            selectedBotId: dm?.botId,
            selectedSessionId: dm?.sessionId,
            onSelectChat: openChat,
            onEditBot: (id) => drawer.open({ kind: "bot_editor", botId: id })
          }
        )
      ] }),
      /* @__PURE__ */ jsx("footer", { className: "dash-sidebar-footer", children: footerActions.map((item) => /* @__PURE__ */ jsxs(
        "button",
        {
          type: "button",
          className: "dash-tool-btn",
          "data-action": item.action,
          title: item.label,
          "aria-label": item.label,
          onClick: item.onClick,
          children: [
            /* @__PURE__ */ jsx(Icon, { name: item.icon, className: "" }),
            item.badge
          ]
        },
        item.action
      )) })
    ] }),
    /* @__PURE__ */ jsxs("main", { className: "dash-stage", children: [
      /* @__PURE__ */ jsx("div", { className: "dash-stage-actions", children: /* @__PURE__ */ jsxs(
        "button",
        {
          type: "button",
          className: "dash-pill-btn",
          "data-action": "toggle-side-panel",
          "data-active": panelOpen,
          title: panelLabel,
          "aria-label": panelLabel,
          "aria-pressed": panelOpen,
          onClick: () => setPanelPinnedOpen(!panelOpen),
          children: [
            /* @__PURE__ */ jsx(Icon, { name: "panel-right", className: "dash-pill-icon" }),
            taskCount > 0 && /* @__PURE__ */ jsxs("span", { "data-task-count": taskCount, children: [
              "Tasks \xB7 ",
              taskCount
            ] })
          ]
        }
      ) }),
      /* @__PURE__ */ jsx(
        ChatPane,
        {
          mode: view?.kind === "group" ? "group" : "dm",
          projectId,
          botId: dm?.botId,
          sessionId: dm?.sessionId,
          onSessionChange: (id) => {
            if (dm) setPicked({ ...dm, sessionId: id });
          },
          onTaskSpawned: () => setPanelPinnedOpen(true),
          onInspectSession: inspectSession,
          onOpenBotChat: (botId, chatProject) => openChat(botId, void 0, chatProject)
        }
      )
    ] }),
    /* @__PURE__ */ jsxs("aside", { className: "dash-side-panel", "data-collapsed": !panelOpen, children: [
      dm?.projectId === null ? /* @__PURE__ */ jsx(NoProjectDetails, {}) : /* @__PURE__ */ jsx(ProjectDetails, { projectId, onManageContext: openContext }),
      /* @__PURE__ */ jsx(
        ActiveSessionsRail,
        {
          projectId,
          botId: tasksBotId,
          onSelectSession: inspectSession
        }
      )
    ] })
  ] });
}

// skin.tsx
import { jsx as jsx2 } from "skin://sdk/jsx-runtime.js";
var app = document.getElementById("app");
if (app) mountSkin(app, /* @__PURE__ */ jsx2(ClassicDashboard, {}));
