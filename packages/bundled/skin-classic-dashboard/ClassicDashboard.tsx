import { useEffect, useEffectEvent, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { flushSync } from "react-dom";
import {
  ActiveSessionsRail,
  ApprovalBadge,
  BotProfile,
  ChatPane,
  CrewSidebar,
  DecisionReview,
  FilePreview,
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
  useWorld,
  type BotId,
  type CrewPlace,
  type DecisionRef,
  type IconName,
  type ProjectId,
  type SelectedProjectFile,
  type SessionId,
  type WorldStore,
} from "@bot-swarm/skin-sdk";

import type { FocusMessage } from "@bot-swarm/skin-sdk";

const OVERVIEW_PLACE: CrewPlace = { kind: "overview" };

function isDoor(value: unknown): value is "bot" | "project" {
  return value === "bot" || value === "project";
}

function sanitizeStoredFile(raw: unknown): SelectedProjectFile | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (typeof obj.mount_id !== "string" || typeof obj.uri !== "string") return null;
  return typeof obj.name === "string"
    ? { mount_id: obj.mount_id, uri: obj.uri, name: obj.name }
    : { mount_id: obj.mount_id, uri: obj.uri };
}

/** Strips one-shot search fields (`draft`, `message`) so a relaunch opens the clean place. */
function persistablePlace(place: CrewPlace): CrewPlace {
  switch (place.kind) {
    case "overview":
      return OVERVIEW_PLACE;
    case "page":
      return place;
    case "topic":
      return {
        kind: "topic",
        door: place.door,
        botId: place.botId,
        projectId: place.projectId,
        sessionId: place.sessionId,
      };
    case "everyone":
      return { kind: "everyone", projectId: place.projectId };
    case "files":
      return { kind: "files", projectId: place.projectId, file: place.file ?? null };
  }
}

/** Validates a stored `CrewPlace`, falling back to Overview if malformed. */
function sanitizeStoredPlace(raw: unknown): CrewPlace {
  if (!raw || typeof raw !== "object") return OVERVIEW_PLACE;
  const obj = raw as Record<string, unknown>;
  switch (obj.kind) {
    case "overview":
      return OVERVIEW_PLACE;
    case "page":
      if (!isDoor(obj.door)) return OVERVIEW_PLACE;
      if (obj.botId !== undefined && typeof obj.botId !== "string") return OVERVIEW_PLACE;
      if (obj.projectId !== undefined && obj.projectId !== null && typeof obj.projectId !== "string") {
        return OVERVIEW_PLACE;
      }
      return {
        kind: "page",
        door: obj.door,
        ...(obj.botId !== undefined ? { botId: obj.botId } : {}),
        ...(obj.projectId !== undefined ? { projectId: obj.projectId as ProjectId | null } : {}),
      };
    case "topic":
      if (
        !isDoor(obj.door) ||
        typeof obj.botId !== "string" ||
        typeof obj.sessionId !== "string" ||
        (obj.projectId !== null && typeof obj.projectId !== "string")
      ) {
        return OVERVIEW_PLACE;
      }
      return {
        kind: "topic",
        door: obj.door,
        botId: obj.botId,
        projectId: obj.projectId,
        sessionId: obj.sessionId,
      };
    case "everyone":
      if (typeof obj.projectId !== "string") return OVERVIEW_PLACE;
      return { kind: "everyone", projectId: obj.projectId };
    case "files":
      if (typeof obj.projectId !== "string") return OVERVIEW_PLACE;
      return { kind: "files", projectId: obj.projectId, file: sanitizeStoredFile(obj.file) };
    default:
      return OVERVIEW_PLACE;
  }
}

/** The place the user opened while its Bot and Project still exist; else the Overview. */
function currentPlace(world: WorldStore, picked: CrewPlace): CrewPlace {
  const botId = "botId" in picked ? picked.botId : undefined;
  const projectId = "projectId" in picked ? picked.projectId : undefined;
  const exists =
    (!botId || world.getBots().some((b) => b.id === botId)) &&
    (!projectId || world.getProjects().some((p) => p.id === projectId));
  return exists ? picked : OVERVIEW_PLACE;
}

/** Right-side views that survive a restart (decisions are transient and not restored). */
type StoredSideView =
  /** The Project of the open place, and the Tasks. */
  | { kind: "work" }
  | { kind: "bot"; botId: BotId };

/** What the right side shows. The user opens it, and it stays until the user closes it. */
type TransientSideView =
  | { kind: "decision"; decision: DecisionRef }
  | { kind: "file"; projectId: ProjectId; file: SelectedProjectFile; line?: number | null };

type SideView = StoredSideView | TransientSideView;

function resolveStoredSide(world: WorldStore, raw: unknown): StoredSideView | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (obj.kind === "work") return { kind: "work" };
  if (obj.kind === "bot" && typeof obj.botId === "string") {
    return world.getBots().some((b) => b.id === obj.botId)
      ? { kind: "bot", botId: obj.botId }
      : null;
  }
  return null;
}

/** The sides, as the app remembers them. style.css also keeps room for the center. */
interface Sides {
  left: number;
  leftOpen: boolean;
  right: number;
}
const LEFT = { min: 200, max: 420, initial: 256 };
const RIGHT = { min: 240, max: 820, initial: 320 };
const FIRST_SIDES: Sides = { left: LEFT.initial, leftOpen: true, right: RIGHT.initial };

function clampWidth(value: unknown, bounds: { min: number; max: number; initial: number }): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return bounds.initial;
  return Math.min(bounds.max, Math.max(bounds.min, value));
}

function sanitizeSides(raw: unknown): Sides {
  if (!raw || typeof raw !== "object") return FIRST_SIDES;
  const obj = raw as Record<string, unknown>;
  return {
    left: clampWidth(obj.left, LEFT),
    leftOpen: typeof obj.leftOpen === "boolean" ? obj.leftOpen : true,
    right: clampWidth(obj.right, RIGHT),
  };
}

/**
 * The default skin: a native split view built only from Skin SDK components. Left: the crew and
 * the Projects, each with its topics. Center: the Overview, one topic, or a page of topics.
 * Right, closed until the user opens it: the Project of the open place and the Tasks, the
 * profile of a Bot, or a decision with all its details. The user can resize and close both sides.
 */
export function ClassicDashboard(): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const topics = useCrewTopics();
  const [rawPicked, setRawPicked] = useStoredState<CrewPlace>("bs-dash-place", OVERVIEW_PLACE);
  const [transient, setTransient] = useState<{ draft?: string; message?: FocusMessage } | null>(null);
  /** The place before Files: "Insert in chat" returns to it. */
  const [rawBeforeFiles, setRawBeforeFiles] = useStoredState<CrewPlace>(
    "bs-dash-before-files",
    OVERVIEW_PLACE,
  );
  const [pendingInsert, setPendingInsert] = useState<{ id: number; text: string } | null>(null);
  const insertCount = useRef(0);
  const [quickFiles, setQuickFiles] = useState<{ id: number; projectId: ProjectId } | null>(null);
  const [rawSide, setStoredSide] = useStoredState<StoredSideView | null>("bs-dash-side", null);
  const [transientSide, setTransientSide] = useState<TransientSideView | null>(null);
  const [rawSides, setSides] = useStoredState<Sides>("bs-dash-sides", FIRST_SIDES, {
    debounceMs: 150,
  });
  const leftRef = useRef<HTMLElement>(null);

  const pickedBase = sanitizeStoredPlace(rawPicked);
  const picked: CrewPlace =
    pickedBase.kind === "overview" && transient?.draft
      ? { ...pickedBase, draft: transient.draft }
      : (pickedBase.kind === "topic" || pickedBase.kind === "everyone") && transient?.message
        ? { ...pickedBase, message: transient.message }
        : pickedBase;
  const beforeFiles = sanitizeStoredPlace(rawBeforeFiles);
  const setPicked = (next: CrewPlace): void => {
    setRawPicked(persistablePlace(next));
    if (next.kind === "overview" && next.draft) setTransient({ draft: next.draft });
    else if ((next.kind === "topic" || next.kind === "everyone") && next.message) {
      setTransient({ message: next.message });
    } else {
      setTransient(null);
    }
  };
  const setBeforeFiles = (next: CrewPlace): void => setRawBeforeFiles(persistablePlace(next));
  const side: SideView | null = transientSide ?? resolveStoredSide(world, rawSide);
  const setSide = (next: SideView | null): void => {
    if (next?.kind === "decision" || next?.kind === "file") {
      setTransientSide(next);
    } else {
      setTransientSide(null);
      setStoredSide(next);
    }
  };
  const sides = sanitizeSides(rawSides);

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

  const toggleLeft = (): void => setSides({ ...sides, leftOpen: !sides.leftOpen });
  const toggleRight = (): void => setSide(side ? null : { kind: "work" });
  /** The keys of the search and of the files need the left side. */
  const showLeft = (): void => {
    if (!sides.leftOpen) flushSync(toggleLeft);
  };

  // ⌘B and ⌥⌘B: the left and the right side. ⌘K: the search. ⌘P: the files of the open Project.
  // ⌘0: its "Everyone". ⌘1..⌘9: the Bots, from the top.
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.shiftKey) return;
    // With ⌥ the key gives another letter, so this asks for the key itself.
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
      leftRef.current?.querySelector<HTMLInputElement>('[data-field="crew-search"]')?.focus();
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
  const leftLabel = `${sides.leftOpen ? "Hide" : "Show"} the left side (⌘B)`;
  const rightLabel = `${side ? "Hide" : "Show"} the right side (⌥⌘B)`;
  const about = (id: BotId): void => setSide({ kind: "bot", botId: id });
  const review = (decision: DecisionRef): void => setSide({ kind: "decision", decision });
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
          onAboutBot={about}
          onAboutProject={() => setSide({ kind: "work" })}
          onReviewDecision={review}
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
          header={<TopicHeader place={place} topics={topics} onOpen={open} onAboutBot={about} />}
          focusMessage={place.message}
          onReviewDecision={review}
          pendingInsert={pendingInsert}
          onSessionChange={(sessionId) => {
            if (place.kind === "topic") setPicked({ ...place, sessionId });
          }}
          onTaskSpawned={() => setSide({ kind: "work" })}
          onInspectSession={inspectSession}
          onOpenFile={
            place.projectId
              ? (file, line) => {
                  const pid = place.projectId;
                  if (pid) setSide({ kind: "file", projectId: pid, file, line });
                }
              : undefined
          }
          onOpenBotChat={(id, chatProject) =>
            open({ kind: "page", door: "bot", botId: id, projectId: chatProject })
          }
        />
      );
  }

  let sideTitle = "";
  let sideContent: ReactNode = null;
  switch (side?.kind) {
    case "work":
      sideTitle = "Project and tasks";
      sideContent = (
        <>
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
        </>
      );
      break;
    case "bot":
      sideTitle = `About ${world.getBots().find((b) => b.id === side.botId)?.name ?? "this Bot"}`;
      sideContent = <BotProfile botId={side.botId} topics={topics} onOpenDetails={editBot} />;
      break;
    case "decision": {
      const { decision } = side;
      sideTitle = "Your decision";
      sideContent = (
        <DecisionReview
          key={decision.key}
          subject={decision.subject}
          decisionKey={decision.key}
          onDone={() => setSide(null)}
        />
      );
      break;
    }
    case "file": {
      const previewProjectId = side.projectId;
      sideTitle = side.file.name ?? "File preview";
      sideContent = (
        <FilePreview
          projectId={previewProjectId}
          file={side.file}
          line={side.line}
          onOpenFile={(nextFile, nextLine) =>
            setSide({ kind: "file", projectId: previewProjectId, file: nextFile, line: nextLine })
          }
          onOpenInFiles={(selected) => openFiles(previewProjectId, selected)}
        />
      );
      break;
    }
  }
  const widths = { "--dash-left": `${sides.left}px`, "--dash-right": `${sides.right}px` } as CSSProperties;

  return (
    <div className="dash-shell" style={widths}>
      <header className="dash-titlebar" data-tauri-drag-region="deep">
        <div className="dash-titlebar-left">
          <button
            type="button"
            className="dash-pill-btn"
            data-action="toggle-left-side"
            data-active={sides.leftOpen}
            title={leftLabel}
            aria-label={leftLabel}
            aria-pressed={sides.leftOpen}
            onClick={toggleLeft}
          >
            <Icon name="panel-left" className="dash-pill-icon" />
          </button>
        </div>
        <span className="dash-titlebar-title">Bot Swarm</span>
        <div className="dash-titlebar-right">
          <button
            type="button"
            className="dash-pill-btn"
            data-action="toggle-side-panel"
            data-active={side !== null}
            title={rightLabel}
            aria-label={rightLabel}
            aria-pressed={side !== null}
            onClick={toggleRight}
          >
            {taskCount > 0 && <span data-task-count={taskCount}>Tasks · {taskCount}</span>}
            <Icon name="panel-right" className="dash-pill-icon" />
          </button>
        </div>
      </header>

      <aside className="dash-sidebar" ref={leftRef} data-collapsed={!sides.leftOpen} inert={!sides.leftOpen}>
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
        <ResizeHandle
          label="Left side"
          side="left"
          width={sides.left}
          {...LEFT}
          onResize={(left) => setSides({ ...sides, left })}
        />
      </aside>

      <main className="dash-stage">
        {center}
      </main>

      <aside className="dash-side-panel" data-collapsed={!side} data-view={side?.kind} inert={!side}>
        <header className="dash-side-head">
          <span>{sideTitle}</span>
          <button
            type="button"
            className="dash-tool-btn"
            data-action="close-side-panel"
            title="Close"
            aria-label="Close"
            onClick={() => setSide(null)}
          >
            <Icon name="x" className="" />
          </button>
        </header>
        <div className="dash-side-content">{sideContent}</div>
        <ResizeHandle
          label="Right side"
          side="right"
          width={sides.right}
          {...RIGHT}
          onResize={(right) => setSides({ ...sides, right })}
        />
      </aside>
    </div>
  );
}
