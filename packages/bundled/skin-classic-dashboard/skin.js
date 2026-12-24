var __create = Object.create;
var __defProp = Object.defineProperty;
var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
var __getOwnPropNames = Object.getOwnPropertyNames;
var __getProtoOf = Object.getPrototypeOf;
var __hasOwnProp = Object.prototype.hasOwnProperty;
var __require = /* @__PURE__ */ ((x) => typeof require !== "undefined" ? require : typeof Proxy !== "undefined" ? new Proxy(x, {
  get: (a, b) => (typeof require !== "undefined" ? require : a)[b]
}) : x)(function(x) {
  if (typeof require !== "undefined") return require.apply(this, arguments);
  throw Error('Dynamic require of "' + x + '" is not supported');
});
var __commonJS = (cb, mod) => function __require2() {
  return mod || (0, cb[__getOwnPropNames(cb)[0]])((mod = { exports: {} }).exports, mod), mod.exports;
};
var __copyProps = (to, from, except, desc) => {
  if (from && typeof from === "object" || typeof from === "function") {
    for (let key of __getOwnPropNames(from))
      if (!__hasOwnProp.call(to, key) && key !== except)
        __defProp(to, key, { get: () => from[key], enumerable: !(desc = __getOwnPropDesc(from, key)) || desc.enumerable });
  }
  return to;
};
var __toESM = (mod, isNodeMode, target) => (target = mod != null ? __create(__getProtoOf(mod)) : {}, __copyProps(
  // If the importer is in node compatibility mode or this is not an ESM
  // file that has been converted to a CommonJS file using a Babel-
  // compatible transform (i.e. "__esModule" has not been set), then set
  // "default" to the CommonJS "module.exports" for node compatibility.
  isNodeMode || !mod || !mod.__esModule ? __defProp(target, "default", { value: mod, enumerable: true }) : target,
  mod
));

// ../../../node_modules/react-dom/cjs/react-dom.development.js
var require_react_dom_development = __commonJS({
  "../../../node_modules/react-dom/cjs/react-dom.development.js"(exports) {
    "use strict";
    (function() {
      function noop() {
      }
      function testStringCoercion(value) {
        return "" + value;
      }
      function createPortal$1(children, containerInfo, implementation) {
        var key = 3 < arguments.length && void 0 !== arguments[3] ? arguments[3] : null;
        if (null == key) key = null;
        else if (key === REACT_OPTIMISTIC_KEY) key = REACT_OPTIMISTIC_KEY;
        else {
          try {
            testStringCoercion(key);
            var JSCompiler_inline_result = false;
          } catch (e) {
            JSCompiler_inline_result = true;
          }
          JSCompiler_inline_result && (console.error(
            "The provided key is an unsupported type %s. This value must be coerced to a string before using it here.",
            "function" === typeof Symbol && Symbol.toStringTag && key[Symbol.toStringTag] || key.constructor.name || "Object"
          ), testStringCoercion(key));
          key = "" + key;
        }
        return {
          $$typeof: REACT_PORTAL_TYPE,
          key,
          children,
          containerInfo,
          implementation
        };
      }
      function getCrossOriginStringAs(as, input) {
        if ("font" === as) return "";
        if ("string" === typeof input)
          return "use-credentials" === input ? input : "";
      }
      function getValueDescriptorExpectingObjectForWarning(thing) {
        return null === thing ? "`null`" : void 0 === thing ? "`undefined`" : "" === thing ? "an empty string" : 'something with type "' + typeof thing + '"';
      }
      function getValueDescriptorExpectingEnumForWarning(thing) {
        return null === thing ? "`null`" : void 0 === thing ? "`undefined`" : "" === thing ? "an empty string" : "string" === typeof thing ? JSON.stringify(thing) : "number" === typeof thing ? "`" + thing + "`" : 'something with type "' + typeof thing + '"';
      }
      function resolveDispatcher() {
        var dispatcher = ReactSharedInternals.H;
        null === dispatcher && console.error(
          "Invalid hook call. Hooks can only be called inside of the body of a function component. This could happen for one of the following reasons:\n1. You might have mismatching versions of React and the renderer (such as React DOM)\n2. You might be breaking the Rules of Hooks\n3. You might have more than one copy of React in the same app\nSee https://react.dev/link/invalid-hook-call for tips about how to debug and fix this problem."
        );
        return dispatcher;
      }
      "undefined" !== typeof __REACT_DEVTOOLS_GLOBAL_HOOK__ && "function" === typeof __REACT_DEVTOOLS_GLOBAL_HOOK__.registerInternalModuleStart && __REACT_DEVTOOLS_GLOBAL_HOOK__.registerInternalModuleStart(Error());
      var React = __require("skin://sdk/react.js"), Internals = {
        d: {
          f: noop,
          r: function() {
            throw Error(
              "Invalid form element. requestFormReset must be passed a form that was rendered by React."
            );
          },
          D: noop,
          C: noop,
          L: noop,
          m: noop,
          X: noop,
          S: noop,
          M: noop
        },
        p: 0,
        findDOMNode: null
      }, REACT_PORTAL_TYPE = Symbol.for("react.portal"), REACT_RECOVERABLE_TYPE = Symbol.for("react.recoverable"), REACT_OPTIMISTIC_KEY = Symbol.for("react.optimistic_key"), ReactSharedInternals = React.__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;
      "function" === typeof Map && null != Map.prototype && "function" === typeof Map.prototype.forEach && "function" === typeof Set && null != Set.prototype && "function" === typeof Set.prototype.clear && "function" === typeof Set.prototype.forEach || console.error(
        "React depends on Map and Set built-in types. Make sure that you load a polyfill in older browsers. https://reactjs.org/link/react-polyfills"
      );
      exports.__DOM_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE = Internals;
      exports.browser = function(reason) {
        return { $$typeof: REACT_RECOVERABLE_TYPE, _reason: reason };
      };
      exports.createPortal = function(children, container) {
        var key = 2 < arguments.length && void 0 !== arguments[2] ? arguments[2] : null;
        if (!container || 1 !== container.nodeType && 9 !== container.nodeType && 11 !== container.nodeType)
          throw Error("Target container is not a DOM element.");
        return createPortal$1(children, container, null, key);
      };
      exports.flushSync = function(fn) {
        var previousTransition = ReactSharedInternals.T, previousUpdatePriority = Internals.p;
        try {
          if (ReactSharedInternals.T = null, Internals.p = 2, fn)
            return fn();
        } finally {
          ReactSharedInternals.T = previousTransition, Internals.p = previousUpdatePriority, Internals.d.f() && console.error(
            "flushSync was called from inside a lifecycle method. React cannot flush when React is already rendering. Consider moving this call to a scheduler task or micro task."
          );
        }
      };
      exports.preconnect = function(href, options) {
        "string" === typeof href && href ? null != options && "object" !== typeof options ? console.error(
          "ReactDOM.preconnect(): Expected the `options` argument (second) to be an object but encountered %s instead. The only supported option at this time is `crossOrigin` which accepts a string.",
          getValueDescriptorExpectingEnumForWarning(options)
        ) : null != options && "string" !== typeof options.crossOrigin && console.error(
          "ReactDOM.preconnect(): Expected the `crossOrigin` option (second argument) to be a string but encountered %s instead. Try removing this option or passing a string value instead.",
          getValueDescriptorExpectingObjectForWarning(options.crossOrigin)
        ) : console.error(
          "ReactDOM.preconnect(): Expected the `href` argument (first) to be a non-empty string but encountered %s instead.",
          getValueDescriptorExpectingObjectForWarning(href)
        );
        "string" === typeof href && (options ? (options = options.crossOrigin, options = "string" === typeof options ? "use-credentials" === options ? options : "" : void 0) : options = null, Internals.d.C(href, options));
      };
      exports.prefetchDNS = function(href) {
        if ("string" !== typeof href || !href)
          console.error(
            "ReactDOM.prefetchDNS(): Expected the `href` argument (first) to be a non-empty string but encountered %s instead.",
            getValueDescriptorExpectingObjectForWarning(href)
          );
        else if (1 < arguments.length) {
          var options = arguments[1];
          "object" === typeof options && options.hasOwnProperty("crossOrigin") ? console.error(
            "ReactDOM.prefetchDNS(): Expected only one argument, `href`, but encountered %s as a second argument instead. This argument is reserved for future options and is currently disallowed. It looks like the you are attempting to set a crossOrigin property for this DNS lookup hint. Browsers do not perform DNS queries using CORS and setting this attribute on the resource hint has no effect. Try calling ReactDOM.prefetchDNS() with just a single string argument, `href`.",
            getValueDescriptorExpectingEnumForWarning(options)
          ) : console.error(
            "ReactDOM.prefetchDNS(): Expected only one argument, `href`, but encountered %s as a second argument instead. This argument is reserved for future options and is currently disallowed. Try calling ReactDOM.prefetchDNS() with just a single string argument, `href`.",
            getValueDescriptorExpectingEnumForWarning(options)
          );
        }
        "string" === typeof href && Internals.d.D(href);
      };
      exports.preinit = function(href, options) {
        "string" === typeof href && href ? null == options || "object" !== typeof options ? console.error(
          "ReactDOM.preinit(): Expected the `options` argument (second) to be an object with an `as` property describing the type of resource to be preinitialized but encountered %s instead.",
          getValueDescriptorExpectingEnumForWarning(options)
        ) : "style" !== options.as && "script" !== options.as && console.error(
          'ReactDOM.preinit(): Expected the `as` property in the `options` argument (second) to contain a valid value describing the type of resource to be preinitialized but encountered %s instead. Valid values for `as` are "style" and "script".',
          getValueDescriptorExpectingEnumForWarning(options.as)
        ) : console.error(
          "ReactDOM.preinit(): Expected the `href` argument (first) to be a non-empty string but encountered %s instead.",
          getValueDescriptorExpectingObjectForWarning(href)
        );
        if ("string" === typeof href && options && "string" === typeof options.as) {
          var as = options.as, crossOrigin = getCrossOriginStringAs(as, options.crossOrigin), integrity = "string" === typeof options.integrity ? options.integrity : void 0, fetchPriority = "string" === typeof options.fetchPriority ? options.fetchPriority : void 0;
          "style" === as ? Internals.d.S(
            href,
            "string" === typeof options.precedence ? options.precedence : void 0,
            {
              crossOrigin,
              integrity,
              fetchPriority
            }
          ) : "script" === as && Internals.d.X(href, {
            crossOrigin,
            integrity,
            fetchPriority,
            nonce: "string" === typeof options.nonce ? options.nonce : void 0
          });
        }
      };
      exports.preinitModule = function(href, options) {
        var encountered = "";
        "string" === typeof href && href || (encountered += " The `href` argument encountered was " + getValueDescriptorExpectingObjectForWarning(href) + ".");
        void 0 !== options && "object" !== typeof options ? encountered += " The `options` argument encountered was " + getValueDescriptorExpectingObjectForWarning(options) + "." : options && "as" in options && "script" !== options.as && (encountered += " The `as` option encountered was " + getValueDescriptorExpectingEnumForWarning(options.as) + ".");
        if (encountered)
          console.error(
            "ReactDOM.preinitModule(): Expected up to two arguments, a non-empty `href` string and, optionally, an `options` object with a valid `as` property.%s",
            encountered
          );
        else
          switch (encountered = options && "string" === typeof options.as ? options.as : "script", encountered) {
            case "script":
              break;
            default:
              encountered = getValueDescriptorExpectingEnumForWarning(encountered), console.error(
                'ReactDOM.preinitModule(): Currently the only supported "as" type for this function is "script" but received "%s" instead. This warning was generated for `href` "%s". In the future other module types will be supported, aligning with the import-attributes proposal. Learn more here: (https://github.com/tc39/proposal-import-attributes)',
                encountered,
                href
              );
          }
        if ("string" === typeof href)
          if ("object" === typeof options && null !== options) {
            if (null == options.as || "script" === options.as)
              encountered = getCrossOriginStringAs(
                options.as,
                options.crossOrigin
              ), Internals.d.M(href, {
                crossOrigin: encountered,
                integrity: "string" === typeof options.integrity ? options.integrity : void 0,
                nonce: "string" === typeof options.nonce ? options.nonce : void 0,
                fetchPriority: "string" === typeof options.fetchPriority ? options.fetchPriority : void 0
              });
          } else null == options && Internals.d.M(href);
      };
      exports.preload = function(href, options) {
        var encountered = "";
        "string" === typeof href && href || (encountered += " The `href` argument encountered was " + getValueDescriptorExpectingObjectForWarning(href) + ".");
        null == options || "object" !== typeof options ? encountered += " The `options` argument encountered was " + getValueDescriptorExpectingObjectForWarning(options) + "." : "string" === typeof options.as && options.as || (encountered += " The `as` option encountered was " + getValueDescriptorExpectingObjectForWarning(options.as) + ".");
        encountered && console.error(
          'ReactDOM.preload(): Expected two arguments, a non-empty `href` string and an `options` object with an `as` property valid for a `<link rel="preload" as="..." />` tag.%s',
          encountered
        );
        if ("string" === typeof href && "object" === typeof options && null !== options && "string" === typeof options.as) {
          encountered = options.as;
          var crossOrigin = getCrossOriginStringAs(
            encountered,
            options.crossOrigin
          );
          Internals.d.L(href, encountered, {
            crossOrigin,
            integrity: "string" === typeof options.integrity ? options.integrity : void 0,
            nonce: "string" === typeof options.nonce ? options.nonce : void 0,
            type: "string" === typeof options.type ? options.type : void 0,
            fetchPriority: "string" === typeof options.fetchPriority ? options.fetchPriority : void 0,
            referrerPolicy: "string" === typeof options.referrerPolicy ? options.referrerPolicy : void 0,
            imageSrcSet: "string" === typeof options.imageSrcSet ? options.imageSrcSet : void 0,
            imageSizes: "string" === typeof options.imageSizes ? options.imageSizes : void 0,
            media: "string" === typeof options.media ? options.media : void 0
          });
        }
      };
      exports.preloadModule = function(href, options) {
        var encountered = "";
        "string" === typeof href && href || (encountered += " The `href` argument encountered was " + getValueDescriptorExpectingObjectForWarning(href) + ".");
        void 0 !== options && "object" !== typeof options ? encountered += " The `options` argument encountered was " + getValueDescriptorExpectingObjectForWarning(options) + "." : options && "as" in options && "string" !== typeof options.as && (encountered += " The `as` option encountered was " + getValueDescriptorExpectingObjectForWarning(options.as) + ".");
        encountered && console.error(
          'ReactDOM.preloadModule(): Expected two arguments, a non-empty `href` string and, optionally, an `options` object with an `as` property valid for a `<link rel="modulepreload" as="..." />` tag.%s',
          encountered
        );
        "string" === typeof href && (options ? (encountered = getCrossOriginStringAs(
          options.as,
          options.crossOrigin
        ), Internals.d.m(href, {
          as: "string" === typeof options.as && "script" !== options.as ? options.as : void 0,
          crossOrigin: encountered,
          integrity: "string" === typeof options.integrity ? options.integrity : void 0,
          nonce: "string" === typeof options.nonce ? options.nonce : void 0,
          fetchPriority: "string" === typeof options.fetchPriority ? options.fetchPriority : void 0
        })) : Internals.d.m(href));
      };
      exports.requestFormReset = function(form) {
        Internals.d.r(form);
      };
      exports.unstable_batchedUpdates = function(fn, a) {
        return fn(a);
      };
      exports.useFormState = function(action, initialState, permalink) {
        return resolveDispatcher().useFormState(action, initialState, permalink);
      };
      exports.useFormStatus = function() {
        return resolveDispatcher().useHostTransitionStatus();
      };
      exports.version = "19.3.1";
      "undefined" !== typeof __REACT_DEVTOOLS_GLOBAL_HOOK__ && "function" === typeof __REACT_DEVTOOLS_GLOBAL_HOOK__.registerInternalModuleStop && __REACT_DEVTOOLS_GLOBAL_HOOK__.registerInternalModuleStop(Error());
    })();
  }
});

// ../../../node_modules/react-dom/index.js
var require_react_dom = __commonJS({
  "../../../node_modules/react-dom/index.js"(exports, module) {
    "use strict";
    if (false) {
      checkDCE();
      module.exports = null;
    } else {
      module.exports = require_react_dom_development();
    }
  }
});

// skin.tsx
import { mountSkin } from "skin://sdk/index.js";

// ClassicDashboard.tsx
var import_react_dom = __toESM(require_react_dom(), 1);
import { useEffect, useEffectEvent, useRef, useState } from "skin://sdk/react.js";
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
    if (!sides.leftOpen) (0, import_react_dom.flushSync)(toggleLeft);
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
    /* @__PURE__ */ jsxs("main", { className: "dash-stage", children: [
      /* @__PURE__ */ jsxs("div", { className: "dash-stage-actions", children: [
        /* @__PURE__ */ jsx(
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
        ),
        /* @__PURE__ */ jsxs(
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
              /* @__PURE__ */ jsx(Icon, { name: "panel-right", className: "dash-pill-icon" }),
              taskCount > 0 && /* @__PURE__ */ jsxs("span", { "data-task-count": taskCount, children: [
                "Tasks \xB7 ",
                taskCount
              ] })
            ]
          }
        )
      ] }),
      center
    ] }),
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
/*! Bundled license information:

react-dom/cjs/react-dom.development.js:
  (**
   * @license React
   * react-dom.development.js
   *
   * Copyright (c) Meta Platforms, Inc. and affiliates.
   *
   * This source code is licensed under the MIT license found in the
   * LICENSE file in the root directory of this source tree.
   *)
*/
