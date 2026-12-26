// skin.tsx
import { mountSkin } from "skin://sdk/index.js";

// ClassicDashboard.tsx
import { useEffect, useEffectEvent, useRef, useState } from "skin://sdk/react.js";
import { flushSync } from "skin://sdk/react-dom.js";
import {
  ActiveSessionsRail,
  ApprovalBadge,
  BotProfile,
  ChatPane,
  CrewSidebar,
  DecisionReview,
  Icon,
  NoProjectDetails,
  Overview,
  ProjectDetails,
  ProjectFilesView,
  ResizeHandle,
  TopicHeader,
  TopicPage,
  useCrewTopics,
  useDrawer,
  useSkinClient,
  useStoredState,
  useWorld
} from "skin://sdk/index.js";
import { Fragment, jsx, jsxs } from "skin://sdk/jsx-runtime.js";
function currentPlace(world, picked) {
  const botId = "botId" in picked ? picked.botId : void 0;
  const projectId = "projectId" in picked ? picked.projectId : void 0;
  const exists = (!botId || world.getBots().some((b) => b.id === botId)) && (!projectId || world.getProjects().some((p) => p.id === projectId));
  return exists ? picked : { kind: "overview" };
}
var LEFT = { min: 200, max: 420, initial: 256 };
var RIGHT = { min: 240, max: 640, initial: 320 };
var FIRST_SIDES = { left: LEFT.initial, leftOpen: true, right: RIGHT.initial };
function ClassicDashboard() {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const topics = useCrewTopics();
  const [picked, setPicked] = useState({ kind: "overview" });
  const [beforeFiles, setBeforeFiles] = useState({ kind: "overview" });
  const [pendingInsert, setPendingInsert] = useState(null);
  const insertCount = useRef(0);
  const [quickFiles, setQuickFiles] = useState(null);
  const [side, setSide] = useState(null);
  const [sides, setSides] = useStoredState("bs-dash-sides", FIRST_SIDES);
  const leftRef = useRef(null);
  const place = currentPlace(world, picked);
  const projectId = "projectId" in place ? place.projectId ?? void 0 : void 0;
  const botId = "botId" in place ? place.botId : void 0;
  const open = (next) => {
    if (next.kind === "files" && place.kind !== "files") setBeforeFiles(place);
    setPicked(next);
    setPendingInsert(null);
  };
  const openFiles = (id, file) => open({
    kind: "files",
    projectId: id,
    file: file ?? (place.kind === "files" && place.projectId === id ? place.file : null)
  });
  const insertFilePath = (insertPath, fileProjectId) => {
    if (place.kind !== "topic" && place.kind !== "everyone") {
      const last = currentPlace(world, beforeFiles);
      const back = last.kind === "topic" || last.kind === "everyone";
      open(place.kind === "files" && back ? last : { kind: "everyone", projectId: fileProjectId });
    }
    insertCount.current += 1;
    setPendingInsert({ id: insertCount.current, text: insertPath });
  };
  const toggleLeft = () => setSides({ ...sides, leftOpen: !sides.leftOpen });
  const toggleRight = () => setSide(side ? null : { kind: "work" });
  const showLeft = () => {
    if (!sides.leftOpen) flushSync(toggleLeft);
  };
  const onKeyDown = useEffectEvent((ev) => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.shiftKey) return;
    if (ev.code === "KeyB") {
      ev.preventDefault();
      if (ev.altKey) toggleRight();
      else toggleLeft();
      return;
    }
    if (ev.altKey) return;
    if (ev.key.toLowerCase() === "k" && !sides.leftOpen) {
      ev.preventDefault();
      showLeft();
      leftRef.current?.querySelector('[data-field="crew-search"]')?.focus();
      return;
    }
    if (ev.key.toLowerCase() === "p" || ev.key === "0") {
      const id = projectId ?? world.getProjects().at(0)?.id;
      if (!id) return;
      ev.preventDefault();
      if (ev.key === "0") open({ kind: "everyone", projectId: id });
      else {
        showLeft();
        setQuickFiles((prev) => ({ id: (prev?.id ?? 0) + 1, projectId: id }));
      }
      return;
    }
    const index = Number(ev.key) - 1;
    const bot = index >= 0 && index < 9 ? world.getBots().at(index) : void 0;
    if (!bot) return;
    ev.preventDefault();
    open({ kind: "page", door: "bot", botId: bot.id });
  });
  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
  const taskCount = world.getSessions({ projectId, botId }).filter((s) => s.kind !== "chat").length;
  const leftLabel = `${sides.leftOpen ? "Hide" : "Show"} the left side (\u2318B)`;
  const rightLabel = `${side ? "Hide" : "Show"} the right side (\u2325\u2318B)`;
  const about = (id) => setSide({ kind: "bot", botId: id });
  const review = (decision) => setSide({ kind: "decision", decision });
  const inspectSession = (sessionId) => drawer.open({ kind: "session_inspector", sessionId });
  const openContext = (id) => drawer.open({ kind: "context_manager", projectId: id });
  const editBot = (id) => drawer.open({ kind: "bot_editor", botId: id });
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
  let center;
  switch (place.kind) {
    case "overview":
      center = /* @__PURE__ */ jsx(Overview, { topics, onOpen: open, draft: place.draft, onInspectSession: inspectSession });
      break;
    case "page":
      center = /* @__PURE__ */ jsx(
        TopicPage,
        {
          place,
          topics,
          onOpen: open,
          onAboutBot: about,
          onAboutProject: () => setSide({ kind: "work" }),
          onReviewDecision: review
        }
      );
      break;
    case "files":
      center = /* @__PURE__ */ jsx(
        ProjectFilesView,
        {
          projectId: place.projectId,
          selectedFile: place.file,
          onSelectFile: (file) => setPicked({ ...place, file }),
          onManageContext: openContext,
          onInsertInChat: (path) => insertFilePath(path, place.projectId),
          onOpenOtherProjectFile: openFiles
        }
      );
      break;
    case "topic":
    case "everyone":
      center = /* @__PURE__ */ jsx(
        ChatPane,
        {
          mode: place.kind === "topic" ? "dm" : "group",
          projectId: place.projectId,
          botId,
          sessionId: place.kind === "topic" ? place.sessionId : void 0,
          header: /* @__PURE__ */ jsx(TopicHeader, { place, topics, onOpen: open, onAboutBot: about }),
          focusMessage: place.message,
          onReviewDecision: review,
          pendingInsert,
          onSessionChange: (sessionId) => {
            if (place.kind === "topic") setPicked({ ...place, sessionId });
          },
          onTaskSpawned: () => setSide({ kind: "work" }),
          onInspectSession: inspectSession,
          onOpenBotChat: (id, chatProject) => open({ kind: "page", door: "bot", botId: id, projectId: chatProject })
        }
      );
  }
  let sideTitle = "";
  let sideContent = null;
  switch (side?.kind) {
    case "work":
      sideTitle = "Project and tasks";
      sideContent = /* @__PURE__ */ jsxs(Fragment, { children: [
        projectId ? /* @__PURE__ */ jsx(
          ProjectDetails,
          {
            projectId,
            onManageContext: openContext,
            onOpenFiles: (id) => openFiles(id),
            onDeleteProject: (id) => drawer.open({ kind: "project_delete", projectId: id })
          }
        ) : place.kind === "topic" && /* @__PURE__ */ jsx(NoProjectDetails, {}),
        /* @__PURE__ */ jsx(ActiveSessionsRail, { projectId, botId, onSelectSession: inspectSession })
      ] });
      break;
    case "bot":
      sideTitle = `About ${world.getBots().find((b) => b.id === side.botId)?.name ?? "this Bot"}`;
      sideContent = /* @__PURE__ */ jsx(BotProfile, { botId: side.botId, topics, onOpenDetails: editBot });
      break;
    case "decision": {
      const { decision } = side;
      sideTitle = "Your decision";
      sideContent = /* @__PURE__ */ jsx(
        DecisionReview,
        {
          subject: decision.subject,
          decisionKey: decision.key,
          onDone: () => setSide(null)
        },
        decision.key
      );
    }
  }
  const widths = { "--dash-left": `${sides.left}px`, "--dash-right": `${sides.right}px` };
  return /* @__PURE__ */ jsxs("div", { className: "dash-shell", style: widths, children: [
    /* @__PURE__ */ jsxs("header", { className: "dash-titlebar", "data-tauri-drag-region": "deep", children: [
      /* @__PURE__ */ jsx("div", { className: "dash-titlebar-left", children: /* @__PURE__ */ jsx(
        "button",
        {
          type: "button",
          className: "dash-pill-btn",
          "data-action": "toggle-left-side",
          "data-active": sides.leftOpen,
          title: leftLabel,
          "aria-label": leftLabel,
          "aria-pressed": sides.leftOpen,
          onClick: toggleLeft,
          children: /* @__PURE__ */ jsx(Icon, { name: "panel-left", className: "dash-pill-icon" })
        }
      ) }),
      /* @__PURE__ */ jsx("span", { className: "dash-titlebar-title", children: "Bot Swarm" }),
      /* @__PURE__ */ jsx("div", { className: "dash-titlebar-right", children: /* @__PURE__ */ jsxs(
        "button",
        {
          type: "button",
          className: "dash-pill-btn",
          "data-action": "toggle-side-panel",
          "data-active": side !== null,
          title: rightLabel,
          "aria-label": rightLabel,
          "aria-pressed": side !== null,
          onClick: toggleRight,
          children: [
            taskCount > 0 && /* @__PURE__ */ jsxs("span", { "data-task-count": taskCount, children: [
              "Tasks \xB7 ",
              taskCount
            ] }),
            /* @__PURE__ */ jsx(Icon, { name: "panel-right", className: "dash-pill-icon" })
          ]
        }
      ) })
    ] }),
    /* @__PURE__ */ jsxs("aside", { className: "dash-sidebar", ref: leftRef, "data-collapsed": !sides.leftOpen, inert: !sides.leftOpen, children: [
      /* @__PURE__ */ jsx("div", { className: "dash-sidebar-scroll", children: /* @__PURE__ */ jsx(
        CrewSidebar,
        {
          topics,
          place,
          onOpen: open,
          quickFiles,
          onInsertFilePath: (path, _file, id) => insertFilePath(path, id),
          onManageContext: openContext,
          onCreateProject: () => drawer.open({
            kind: "project_create",
            onCreated: (id) => open({ kind: "page", door: "project", projectId: id })
          })
        }
      ) }),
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
      )) }),
      /* @__PURE__ */ jsx(
        ResizeHandle,
        {
          label: "Left side",
          side: "left",
          width: sides.left,
          ...LEFT,
          onResize: (left) => setSides({ ...sides, left })
        }
      )
    ] }),
    /* @__PURE__ */ jsx("main", { className: "dash-stage", children: center }),
    /* @__PURE__ */ jsxs("aside", { className: "dash-side-panel", "data-collapsed": !side, "data-view": side?.kind, inert: !side, children: [
      /* @__PURE__ */ jsxs("header", { className: "dash-side-head", children: [
        /* @__PURE__ */ jsx("span", { children: sideTitle }),
        /* @__PURE__ */ jsx(
          "button",
          {
            type: "button",
            className: "dash-tool-btn",
            "data-action": "close-side-panel",
            title: "Close",
            "aria-label": "Close",
            onClick: () => setSide(null),
            children: /* @__PURE__ */ jsx(Icon, { name: "x", className: "" })
          }
        )
      ] }),
      /* @__PURE__ */ jsx("div", { className: "dash-side-content", children: sideContent }),
      /* @__PURE__ */ jsx(
        ResizeHandle,
        {
          label: "Right side",
          side: "right",
          width: sides.right,
          ...RIGHT,
          onResize: (right) => setSides({ ...sides, right })
        }
      )
    ] })
  ] });
}

// skin.tsx
import { jsx as jsx2 } from "skin://sdk/jsx-runtime.js";
var app = document.getElementById("app");
if (app) mountSkin(app, /* @__PURE__ */ jsx2(ClassicDashboard, {}));
