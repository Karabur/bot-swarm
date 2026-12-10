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
  NodeProjectSwitcher,
  useDrawer,
  useSkinClient,
  useWorld
} from "skin://sdk/index.js";
import { jsx, jsxs } from "skin://sdk/jsx-runtime.js";
function ClassicDashboard() {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const [nodeId, setNodeId] = useState();
  const [pickedProjectId, setPickedProjectId] = useState();
  const [pickedBotId, setPickedBotId] = useState();
  const [groupChat, setGroupChat] = useState(false);
  const [openChat, setOpenChat] = useState();
  const [tasksPinnedOpen, setTasksPinnedOpen] = useState(null);
  const projects = world.getProjects(nodeId);
  const projectId = projects.find((project) => project.id === pickedProjectId)?.id ?? projects.at(0)?.id;
  const bots = world.getBots(projectId);
  const botId = bots.find((bot) => bot.id === pickedBotId)?.id ?? bots.at(0)?.id;
  const sessionId = openChat && openChat.botId === botId && openChat.projectId === projectId ? openChat.sessionId : void 0;
  const openBotChat = (id, chatId) => {
    setPickedBotId(id);
    setGroupChat(false);
    setOpenChat(chatId ? { projectId, botId: id, sessionId: chatId } : void 0);
  };
  const onKeyDown = useEffectEvent((ev) => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      ev.preventDefault();
      setGroupChat(true);
      return;
    }
    const index = Number(ev.key) - 1;
    const bot = index >= 0 && index < 9 ? world.getBots(projectId).at(index) : void 0;
    if (bot) {
      ev.preventDefault();
      openBotChat(bot.id);
    }
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
  const tasksBotId = groupChat ? void 0 : botId;
  const taskCount = world.getSessions({ projectId, botId: tasksBotId }).filter((session) => session.kind !== "chat").length;
  const tasksOpen = tasksPinnedOpen ?? taskCount > 0;
  const inspectSession = (sessionId2) => drawer.open({ kind: "session_inspector", sessionId: sessionId2 });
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
      onClick: () => drawer.open({ kind: "context_manager", projectId: projectId ?? "proj_workspace" })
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
        /* @__PURE__ */ jsx(
          NodeProjectSwitcher,
          {
            selectedNodeId: nodeId,
            selectedProjectId: projectId,
            onSelectNode: setNodeId,
            onSelectProject: setPickedProjectId,
            onCreateProject: () => drawer.open({ kind: "project_create", onCreated: setPickedProjectId })
          }
        ),
        /* @__PURE__ */ jsx(
          BotRoster,
          {
            projectId,
            selectedBotId: botId,
            selectedSessionId: sessionId,
            groupActive: groupChat,
            onSelectBot: openBotChat,
            onSelectChat: openBotChat,
            onSelectGroup: () => setGroupChat(true),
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
      /* @__PURE__ */ jsx("div", { className: "dash-stage-actions", children: /* @__PURE__ */ jsx(
        "button",
        {
          type: "button",
          className: "dash-pill-btn",
          "data-action": "toggle-tasks-rail",
          "data-active": tasksOpen,
          onClick: () => setTasksPinnedOpen(!tasksOpen),
          children: taskCount > 0 ? `Tasks \xB7 ${taskCount}` : "Tasks"
        }
      ) }),
      /* @__PURE__ */ jsx(
        ChatPane,
        {
          mode: groupChat ? "group" : "dm",
          projectId,
          botId,
          sessionId: groupChat ? void 0 : sessionId,
          onSessionChange: (id) => {
            if (botId) setOpenChat({ projectId, botId, sessionId: id });
          },
          onTaskSpawned: () => setTasksPinnedOpen(true),
          onInspectSession: inspectSession
        }
      )
    ] }),
    /* @__PURE__ */ jsx("aside", { className: "dash-tasks-drawer", "data-collapsed": !tasksOpen, children: /* @__PURE__ */ jsx(
      ActiveSessionsRail,
      {
        projectId,
        botId: tasksBotId,
        onSelectSession: inspectSession
      }
    ) })
  ] });
}

// skin.tsx
import { jsx as jsx2 } from "skin://sdk/jsx-runtime.js";
var app = document.getElementById("app");
if (app) mountSkin(app, /* @__PURE__ */ jsx2(ClassicDashboard, {}));
