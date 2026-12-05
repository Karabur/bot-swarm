// skin.tsx
import { mountSkin } from "skin://sdk/index.js";

// ClassicDashboard.tsx
import { useState } from "skin://sdk/react.js";
import {
  ActiveSessionsRail,
  BotRoster,
  ChatPane,
  NodeProjectSwitcher,
  useDrawer as useDrawer2,
  useWorld
} from "skin://sdk/index.js";

// SidebarFooter.tsx
import {
  Icon,
  useDrawer,
  useSkinClient
} from "skin://sdk/index.js";
import { jsx, jsxs } from "skin://sdk/jsx-runtime.js";
function SidebarFooter({ projectId }) {
  const client = useSkinClient();
  const drawer = useDrawer();
  return /* @__PURE__ */ jsxs("footer", { className: "dash-sidebar-footer", children: [
    /* @__PURE__ */ jsx(
      ToolButton,
      {
        label: "Settings",
        action: "open-settings",
        icon: "settings",
        onClick: () => void client.settings_open_window().catch(() => {
        })
      }
    ),
    /* @__PURE__ */ jsx(
      ToolButton,
      {
        label: "Workflows",
        action: "open-workflows",
        icon: "zap",
        onClick: () => drawer.open({ kind: "workflow_launcher", projectId })
      }
    ),
    /* @__PURE__ */ jsx(
      ToolButton,
      {
        label: "Context",
        action: "open-context",
        icon: "folder-plus",
        onClick: () => drawer.open({ kind: "context_manager", projectId: projectId ?? "proj_workspace" })
      }
    ),
    /* @__PURE__ */ jsx(
      ToolButton,
      {
        label: "Extensions",
        action: "open-packages",
        icon: "blocks",
        onClick: () => drawer.open({ kind: "package_manager" })
      }
    )
  ] });
}
function ToolButton(props) {
  return /* @__PURE__ */ jsx(
    "button",
    {
      type: "button",
      className: "dash-tool-btn",
      "data-action": props.action,
      title: props.label,
      "aria-label": props.label,
      onClick: props.onClick,
      children: /* @__PURE__ */ jsx(Icon, { name: props.icon, className: "" })
    }
  );
}

// useChatShortcuts.ts
import { useEffect, useEffectEvent } from "skin://sdk/react.js";
function useChatShortcuts(shortcuts) {
  const onKeyDown = useEffectEvent((ev) => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      ev.preventDefault();
      shortcuts.onGroupChat();
      return;
    }
    const index = Number(ev.key) - 1;
    if (index >= 0 && index < 9 && shortcuts.onBotChat(index)) ev.preventDefault();
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
}

// ClassicDashboard.tsx
import { jsx as jsx2, jsxs as jsxs2 } from "skin://sdk/jsx-runtime.js";
function ClassicDashboard() {
  const world = useWorld();
  const drawer = useDrawer2();
  const [nodeId, setNodeId] = useState();
  const [pickedProjectId, setPickedProjectId] = useState();
  const [pickedBotId, setPickedBotId] = useState();
  const [groupChat, setGroupChat] = useState(false);
  const [tasksPinnedOpen, setTasksPinnedOpen] = useState(null);
  const projectId = pickedProjectId ?? world.getProjects().at(0)?.id;
  const bots = world.getBots(projectId);
  const botId = bots.find((bot) => bot.id === pickedBotId)?.id ?? bots.at(0)?.id;
  const openBotChat = (id) => {
    setPickedBotId(id);
    setGroupChat(false);
  };
  useChatShortcuts({
    onGroupChat: () => setGroupChat(true),
    onBotChat: (index) => {
      const bot = world.getBots(projectId).at(index);
      if (bot) openBotChat(bot.id);
      return Boolean(bot);
    }
  });
  const tasksBotId = groupChat ? void 0 : botId;
  const taskCount = world.getSessions({ projectId, botId: tasksBotId }).filter((session) => session.kind !== "chat").length;
  const tasksOpen = tasksPinnedOpen ?? taskCount > 0;
  const inspectSession = (sessionId) => drawer.open({ kind: "session_inspector", sessionId });
  return /* @__PURE__ */ jsxs2("div", { className: "dash-shell", children: [
    /* @__PURE__ */ jsxs2("aside", { className: "dash-sidebar", children: [
      /* @__PURE__ */ jsxs2("div", { className: "dash-sidebar-scroll", children: [
        /* @__PURE__ */ jsx2(
          NodeProjectSwitcher,
          {
            selectedNodeId: nodeId,
            selectedProjectId: projectId,
            onSelectNode: setNodeId,
            onSelectProject: setPickedProjectId,
            onCreateProject: () => drawer.open({ kind: "project_create", onCreated: setPickedProjectId })
          }
        ),
        /* @__PURE__ */ jsx2(
          BotRoster,
          {
            projectId,
            selectedBotId: botId,
            groupActive: groupChat,
            onSelectBot: openBotChat,
            onSelectGroup: () => setGroupChat(true),
            onEditBot: (id) => drawer.open({ kind: "bot_editor", botId: id })
          }
        )
      ] }),
      /* @__PURE__ */ jsx2(SidebarFooter, { projectId })
    ] }),
    /* @__PURE__ */ jsxs2("main", { className: "dash-stage", children: [
      /* @__PURE__ */ jsx2("div", { className: "dash-stage-actions", children: /* @__PURE__ */ jsx2(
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
      /* @__PURE__ */ jsx2(
        ChatPane,
        {
          mode: groupChat ? "group" : "dm",
          projectId,
          botId,
          onTaskSpawned: () => setTasksPinnedOpen(true),
          onInspectSession: inspectSession
        }
      )
    ] }),
    /* @__PURE__ */ jsx2("aside", { className: "dash-tasks-drawer", "data-collapsed": !tasksOpen, children: /* @__PURE__ */ jsx2(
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
import { jsx as jsx3 } from "skin://sdk/jsx-runtime.js";
var app = document.getElementById("app");
if (app) mountSkin(app, /* @__PURE__ */ jsx3(ClassicDashboard, {}));
