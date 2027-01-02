import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from "react";
import {
  ApprovalBadge,
  useDrawer,
  usePrefersReducedMotion,
  useStoredState,
  useWorld,
  type BotId,
  type ContextMountSpec,
  type DrawerRequest,
  type ProjectId,
} from "@bot-swarm/skin-sdk";
import {
  RpgWorldCanvas,
  WORLD_HEIGHT,
  WORLD_WIDTH,
  computeWorldLayout,
  type WorldRenderEntity,
} from "./world-canvas.js";

export interface RpgIslandsProps {
  /** The context mounts of each Project, by Project id. The stage draws the external ones as portals. */
  mountsByProject?: Record<ProjectId, ContextMountSpec[]>;
}

interface Tooltip {
  text: string;
  left: number;
  top: number;
}

function contextMountsRequest(projectId?: ProjectId): DrawerRequest {
  return { kind: "context_manager", projectId: projectId ?? "proj_default" };
}

function entityDrawerRequest(
  entity: WorldRenderEntity,
  projectId: ProjectId | undefined,
  leadBotId: BotId,
): DrawerRequest | null {
  switch (entity.kind) {
    case "command_tent":
      return { kind: "bot_chat", botId: leadBotId, projectId };
    case "hero":
      return entity.botId ? { kind: "bot_chat", botId: entity.botId, projectId } : null;
    case "quest_board":
      return { kind: "workflow_launcher", projectId };
    case "portal":
      return contextMountsRequest(projectId);
    case "monster":
    case "watchtower":
    case "minion":
      return entity.sessionId
        ? { kind: "session_inspector", sessionId: entity.sessionId }
        : null;
  }
}

function locateOnCanvas(ev: MouseEvent<HTMLCanvasElement>): { left: number; top: number; x: number; y: number } {
  const canvas = ev.currentTarget;
  const rect = canvas.getBoundingClientRect();
  const left = ev.clientX - rect.left;
  const top = ev.clientY - rect.top;
  return {
    left,
    top,
    x: left * (rect.width > 0 ? canvas.width / rect.width : 1),
    y: top * (rect.height > 0 ? canvas.height / rect.height : 1),
  };
}

function describeEntity(entity: WorldRenderEntity): string {
  return entity.intentTooltip ? `${entity.label}: ${entity.intentTooltip}` : entity.label;
}

/**
 * The RPG Islands skin: each Project is an island on a 2D canvas, with its Bots as heroes and
 * its background Sessions as monsters and watchtowers. The panels open in the SDK drawer.
 */
export function RpgIslands({ mountsByProject }: RpgIslandsProps): ReactNode {
  const world = useWorld();
  const drawer = useDrawer();
  const reducedMotion = usePrefersReducedMotion();
  const [pickedProjectId, setPickedProjectId] = useStoredState<ProjectId | null>(
    "bs-rpg-project",
    null,
  );
  const [tooltip, setTooltip] = useState<Tooltip | null>(null);
  const [announcement, setAnnouncement] = useState("");
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const engineRef = useRef<RpgWorldCanvas | null>(null);

  const projects = world.getProjects();
  const projectId =
    projects.find((project) => project.id === pickedProjectId)?.id ?? projects.at(0)?.id;
  const leadBotId: BotId = world.getLeadBot(projectId)?.id ?? "bot_main";
  const mounts = projectId ? mountsByProject?.[projectId] : undefined;
  const targetFps = world.getPowerThrottle().target_fps;
  const worldVersion = world.getVersion();

  const layout = useMemo(
    () => computeWorldLayout(world.getSnapshot(), projectId, mounts),
    [world, worldVersion, projectId, mounts],
  );

  // Mount the canvas engine once and stop it on unmount.
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const engine = new RpgWorldCanvas(canvas);
    engineRef.current = engine;
    return () => {
      engine.stop();
      engineRef.current = null;
    };
  }, []);

  // Sync layout and animation throttling in a single pass (avoids mount rAF thrashing).
  useEffect(() => {
    engineRef.current?.sync(layout, targetFps, reducedMotion);
  }, [layout, targetFps, reducedMotion]);

  // Clear hover tooltip, keyboard focus, and live-region announcement when switching islands.
  useEffect(() => {
    setTooltip(null);
    setAnnouncement("");
    engineRef.current?.setFocusedEntity(null);
  }, [projectId]);

  const activate = (entity: WorldRenderEntity): void => {
    const request = entityDrawerRequest(entity, projectId, leadBotId);
    if (request) drawer.open(request);
  };

  const moveFocus = (engine: RpgWorldCanvas, step: number): void => {
    const entities = engine.getLayout().entities;
    if (entities.length === 0) {
      setAnnouncement("Nothing on this island yet.");
      return;
    }
    const current = engine.getFocusedEntity();
    const idx = current ? entities.findIndex((e) => e.id === current.id) : -1;
    const next =
      idx < 0
        ? step > 0
          ? 0
          : entities.length - 1
        : (idx + step + entities.length) % entities.length;
    const entity = entities[next];
    engine.setFocusedEntity(entity.id);
    setAnnouncement(`${describeEntity(entity)} (${next + 1} of ${entities.length})`);
  };

  const onCanvasKeyDown = (ev: KeyboardEvent<HTMLCanvasElement>): void => {
    const engine = engineRef.current;
    if (!engine) return;
    switch (ev.key) {
      case "ArrowRight":
      case "ArrowDown":
        ev.preventDefault();
        moveFocus(engine, 1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        ev.preventDefault();
        moveFocus(engine, -1);
        break;
      case "Home":
        ev.preventDefault();
        engine.setFocusedEntity(null);
        moveFocus(engine, 1);
        break;
      case "Enter":
      case " ": {
        const entity = engine.getFocusedEntity();
        if (entity) {
          ev.preventDefault();
          activate(entity);
        }
        break;
      }
      case "Escape":
        if (engine.getFocusedEntity()) {
          engine.setFocusedEntity(null);
          setAnnouncement("");
        }
        break;
    }
  };

  const quickActions: Array<{ label: string; meaning: string; action: string; request: DrawerRequest }> = [
    {
      label: "Quest Board",
      meaning: "Workflows",
      action: "open-quest-board",
      request: { kind: "workflow_launcher", projectId },
    },
    {
      label: "Portals",
      meaning: "Project context mounts",
      action: "open-portals",
      request: contextMountsRequest(projectId),
    },
    {
      label: "Hero Sheet",
      meaning: "Edit Bot",
      action: "open-hero-editor",
      request: { kind: "bot_editor", botId: leadBotId },
    },
    {
      label: "Packages",
      meaning: "Packages and skins",
      action: "open-packages",
      request: { kind: "package_manager" },
    },
  ];

  return (
    <div className="rpg-shell">
      <header className="rpg-island-bar" data-tauri-drag-region="deep">
        <div className="rpg-islands-tabs" role="group" aria-label="Projects">
          {projects.map((project) => {
            const active = project.id === projectId;
            return (
              <button
                key={project.id}
                type="button"
                className="rpg-btn"
                data-island-project-id={project.id}
                data-active={active}
                title={`Project: ${project.name}`}
                aria-pressed={active}
                onClick={() => setPickedProjectId(project.id)}
              >
                {`🏝 ${project.name}`}
              </button>
            );
          })}
        </div>
        <div className="rpg-quick-actions">
          {quickActions.map(({ label, meaning, action, request }) => (
            <button
              key={action}
              type="button"
              className="rpg-btn"
              data-action={action}
              title={meaning}
              aria-label={`${label}: ${meaning}`}
              onClick={() => drawer.open(request)}
            >
              {label}
              {request.kind === "package_manager" && <ApprovalBadge packages />}
            </button>
          ))}
        </div>
      </header>

      <main
        className="rpg-stage"
        data-animation={reducedMotion || targetFps <= 0 ? "paused" : "running"}
      >
        <canvas
          ref={canvasRef}
          className="rpg-canvas"
          width={WORLD_WIDTH}
          height={WORLD_HEIGHT}
          tabIndex={0}
          role="application"
          aria-roledescription="world map"
          aria-label="Project world. Arrow keys move between places and Bots, Enter or Space opens the selected one, Escape clears the selection."
          onClick={(ev) => {
            const { x, y } = locateOnCanvas(ev);
            const hit = engineRef.current?.hitTest(x, y);
            if (hit) activate(hit);
          }}
          onMouseMove={(ev) => {
            const { x, y, left, top } = locateOnCanvas(ev);
            const text = engineRef.current?.hitTest(x, y)?.intentTooltip;
            setTooltip(text ? { text, left: left + 12, top: top + 12 } : null);
          }}
          onMouseLeave={() => setTooltip(null)}
          onKeyDown={onCanvasKeyDown}
        />
        <div
          className="rpg-tooltip"
          data-testid="rpg-tooltip"
          style={tooltip ? { display: "block", left: tooltip.left, top: tooltip.top } : undefined}
        >
          {tooltip?.text}
        </div>
        <div className="rpg-sr-only" aria-live="polite" data-testid="rpg-live">
          {announcement}
        </div>
      </main>
    </div>
  );
}
