import type {
  ActivityKind,
  BotId,
  ContextMountSpec,
  FlowEdge,
  ProjectId,
  SessionId,
  SubagentId,
  WorldBot,
  WorldSession,
  WorldSnapshot,
  WorldSubagent,
} from "@bot-swarm/skin-sdk";

export type RpgEntityKind =
  | "command_tent"
  | "quest_board"
  | "portal"
  | "hero"
  | "monster"
  | "watchtower"
  | "minion";

export type HeroPose = "campfire" | "scroll" | "forge" | "sword" | "chest";

export interface WorldRenderEntity {
  id: string;
  kind: RpgEntityKind;
  label: string;
  x: number;
  y: number;
  radius: number;
  scale: number;
  hp?: number;
  pose?: HeroPose;
  intentTooltip?: string;
  botId?: BotId;
  sessionId?: SessionId;
  subagentId?: SubagentId;
  projectId?: ProjectId;
  mountKind?: ContextMountSpec["kind"];
  color: string;
}

export interface ProjectileArc {
  id: string;
  fromX: number;
  fromY: number;
  toX: number;
  toY: number;
  summary: string;
  color: string;
}

export interface WorldLayout {
  width: number;
  height: number;
  projectId?: ProjectId;
  entities: WorldRenderEntity[];
  projectiles: ProjectileArc[];
}

/** The size of the world in canvas pixels. The layout positions are made for this size. */
export const WORLD_WIDTH = 1280;
export const WORLD_HEIGHT = 760;

export function activityToHeroPose(activity: ActivityKind): HeroPose {
  switch (activity) {
    case "reading":
      return "scroll";
    case "editing":
      return "forge";
    case "running_cli":
    case "testing":
      return "sword";
    case "committing":
      return "chest";
    default:
      return "campfire";
  }
}

export function isSubagentActive(sub: WorldSubagent): boolean {
  return (
    sub.state === "queued" ||
    sub.state === "thinking" ||
    sub.state === "acting" ||
    sub.state === "waiting_input"
  );
}

/** Pure deterministic spatial layout for an RPG island given a `WorldSnapshot`. */
export function computeWorldLayout(
  snapshot: WorldSnapshot,
  selectedProjectId?: ProjectId,
  mounts: ContextMountSpec[] = [],
  width = WORLD_WIDTH,
  height = WORLD_HEIGHT,
): WorldLayout {
  const activeProjectId =
    selectedProjectId ?? snapshot.projects[0]?.id ?? undefined;

  const entities: WorldRenderEntity[] = [];
  const centerMap = new Map<string, { x: number; y: number }>();

  // Command Tent & Quest Board anchored on western camp
  const tent: WorldRenderEntity = {
    id: "command_tent",
    kind: "command_tent",
    label: "Command Tent",
    x: 240,
    y: 350,
    radius: 38,
    scale: 1,
    intentTooltip: "Open Command Tent Chat",
    projectId: activeProjectId,
    color: "#f59e0b",
  };
  entities.push(tent);
  centerMap.set(tent.id, { x: tent.x, y: tent.y });

  const questBoard: WorldRenderEntity = {
    id: "quest_board",
    kind: "quest_board",
    label: "Quest Board",
    x: 240,
    y: 520,
    radius: 30,
    scale: 1,
    intentTooltip: "Launch Workflow or Plugin Quest",
    projectId: activeProjectId,
    color: "#eab308",
  };
  entities.push(questBoard);
  centerMap.set(questBoard.id, { x: questBoard.x, y: questBoard.y });

  // Mystic Portals for external Context Mounts
  const externalMounts = mounts.filter((m) => m.kind !== "local_dir");
  externalMounts.forEach((mount, idx) => {
    const label =
      mount.kind === "ssh_dir"
        ? `SSH:${mount.host}`
        : mount.kind === "google_drive"
          ? `GDrive:${mount.folder_id.slice(0, 8)}`
          : mount.kind === "linear"
            ? `Linear:${mount.team}`
            : `Plugin:${mount.connector_id}`;
    const px = 420 + idx * 130;
    const py = 140;
    const portal: WorldRenderEntity = {
      id: `portal_${idx}`,
      kind: "portal",
      label,
      x: px,
      y: py,
      radius: 26,
      scale: 1,
      mountKind: mount.kind,
      intentTooltip: `Mystic Portal (${label})`,
      projectId: activeProjectId,
      color: "#8b5cf6",
    };
    entities.push(portal);
    centerMap.set(portal.id, { x: px, y: py });
  });

  // Heroes (persistent Bots)
  const bots = snapshot.bots.filter(
    (b: WorldBot) =>
      !activeProjectId || !b.project_id || b.project_id === activeProjectId,
  );
  bots.forEach((bot, idx) => {
    const hx = 370 + (idx % 3) * 105;
    const hy = 310 + Math.floor(idx / 3) * 110;
    const pose = activityToHeroPose(bot.activity);
    const hero: WorldRenderEntity = {
      id: bot.id,
      kind: "hero",
      label: bot.name,
      x: hx,
      y: hy,
      radius: 24,
      scale: 1,
      pose,
      botId: bot.id,
      projectId: activeProjectId,
      intentTooltip: `${bot.name} (${bot.state}) · ${bot.activity} [${pose}]`,
      color:
        bot.state === "error" || bot.state === "needs_input"
          ? "#f87171"
          : bot.state === "working"
            ? "#38bdf8"
            : "#4ade80",
    };
    entities.push(hero);
    centerMap.set(bot.id, { x: hx, y: hy });
  });

  // Monsters (task sessions) & Watchtower Patrols (automation sessions)
  const bgSessions = snapshot.sessions.filter(
    (s: WorldSession) =>
      s.kind !== "chat" &&
      (!activeProjectId || !s.project_id || s.project_id === activeProjectId),
  );

  const tasks = bgSessions.filter((s) => s.kind === "task");
  const automations = bgSessions.filter((s) => s.kind === "automation");

  tasks.forEach((sess, idx) => {
    const mx = 790 + (idx % 2) * 190;
    const my = 270 + Math.floor(idx / 2) * 145;
    const hp = Math.max(0, Math.min(1, 1 - (sess.progress ?? 0)));
    const scale = 0.85 + Math.min(5, Math.max(1, sess.complexity ?? 1)) * 0.16;
    const monster: WorldRenderEntity = {
      id: sess.id,
      kind: "monster",
      label: sess.title,
      x: mx,
      y: my,
      radius: Math.round(24 * scale),
      scale,
      hp,
      sessionId: sess.id,
      botId: sess.bot_id ?? undefined,
      projectId: activeProjectId,
      intentTooltip: `${sess.title} · HP ${Math.round(hp * 100)}% (${sess.state})`,
      color:
        sess.state === "completed"
          ? "#4ade80"
          : sess.state === "failed"
            ? "#991b1b"
            : "#ef4444",
    };
    entities.push(monster);
    centerMap.set(sess.id, { x: mx, y: my });
  });

  automations.forEach((sess, idx) => {
    const wx = 820 + idx * 140;
    const wy = 560;
    const tower: WorldRenderEntity = {
      id: sess.id,
      kind: "watchtower",
      label: sess.title,
      x: wx,
      y: wy,
      radius: 26,
      scale: 1,
      sessionId: sess.id,
      intentTooltip: `Watchtower: ${sess.title} (${sess.state})`,
      color: "#38bdf8",
    };
    entities.push(tower);
    centerMap.set(sess.id, { x: wx, y: wy });
  });

  // Active Summoned Minions (Subagents) orbiting their session target
  const activeSubs = snapshot.subagents.filter(isSubagentActive);
  activeSubs.forEach((sub, idx) => {
    const anchor = centerMap.get(sub.session_id) ?? { x: 640, y: 360 };
    const angle = (idx / Math.max(1, activeSubs.length)) * Math.PI * 2;
    const sx = Math.round(anchor.x + Math.cos(angle) * 56);
    const sy = Math.round(anchor.y + Math.sin(angle) * 56);
    const minion: WorldRenderEntity = {
      id: sub.id,
      kind: "minion",
      label: sub.role,
      x: sx,
      y: sy,
      radius: 14,
      scale: 0.75,
      sessionId: sub.session_id,
      subagentId: sub.id,
      intentTooltip: `Minion ${sub.role} (${sub.activity})`,
      color: "#c084fc",
    };
    entities.push(minion);
    centerMap.set(sub.id, { x: sx, y: sy });
  });

  // FlowEdge Spell/Arrow Projectiles
  const projectiles: ProjectileArc[] = [];
  for (const flow of snapshot.recent_flows.slice(0, 12)) {
    const fromPos = centerMap.get(flow.from_id) ?? { x: tent.x, y: tent.y };
    const toPos = centerMap.get(flow.to_id) ?? { x: 790, y: 270 };
    projectiles.push({
      id: flow.id,
      fromX: fromPos.x,
      fromY: fromPos.y,
      toX: toPos.x,
      toY: toPos.y,
      summary: flow.summary,
      color: flow.kind === "task_callback" ? "#4ade80" : "#fbbf24",
    });
  }

  return { width, height, projectId: activeProjectId, entities, projectiles };
}

/** A world with nothing on it: what the canvas shows before its first `setLayout`. */
const EMPTY_LAYOUT: WorldLayout = {
  width: WORLD_WIDTH,
  height: WORLD_HEIGHT,
  entities: [],
  projectiles: [],
};

export class RpgWorldCanvas {
  readonly canvas: HTMLCanvasElement;
  private layout: WorldLayout;
  private panX = 0;
  private panY = 0;
  private zoom = 1;
  private phase = 0;
  private targetFps = 60;
  private rafId: number | null = null;
  private paused = false;
  /** `prefers-reduced-motion`: draw still frames only (review-3 U22). */
  private reducedMotion = false;
  /** Entity chosen with the keyboard; drawn with a focus ring. */
  private focusedId: string | null = null;

  constructor(canvas: HTMLCanvasElement, initialLayout: WorldLayout = EMPTY_LAYOUT) {
    this.canvas = canvas;
    this.layout = initialLayout;
  }

  setLayout(layout: WorldLayout): void {
    this.layout = layout;
    this.draw();
  }

  getLayout(): WorldLayout {
    return this.layout;
  }

  setPanZoom(panX: number, panY: number, zoom: number): void {
    this.panX = panX;
    this.panY = panY;
    this.zoom = Math.max(0.4, Math.min(2.5, zoom));
    this.draw();
  }

  setTargetFps(fps: number): void {
    this.targetFps = fps;
    if (fps <= 0) {
      this.paused = true;
      this.stop();
      this.draw();
    } else {
      this.paused = false;
      this.start();
    }
  }

  isPaused(): boolean {
    return this.paused;
  }

  /** Stops (or allows) animation for users who ask for less motion. */
  setReducedMotion(reduce: boolean): void {
    this.reducedMotion = reduce;
    if (reduce) {
      this.stop();
      this.phase = 0;
      this.draw();
    } else if (this.targetFps > 0) {
      this.paused = false;
      this.start();
    }
  }

  isAnimating(): boolean {
    return this.rafId !== null;
  }

  /** Marks the keyboard-selected entity (`null` clears it). */
  setFocusedEntity(id: string | null): void {
    this.focusedId = id;
    this.draw();
  }

  getFocusedEntity(): WorldRenderEntity | null {
    return this.layout.entities.find((e) => e.id === this.focusedId) ?? null;
  }

  hitTest(clientX: number, clientY: number): WorldRenderEntity | null {
    const wx = (clientX - this.panX) / this.zoom;
    const wy = (clientY - this.panY) / this.zoom;
    for (let i = this.layout.entities.length - 1; i >= 0; i--) {
      const ent = this.layout.entities[i];
      const dx = wx - ent.x;
      const dy = wy - ent.y;
      if (dx * dx + dy * dy <= ent.radius * ent.radius) {
        return ent;
      }
    }
    return null;
  }

  start(): void {
    if (this.reducedMotion) {
      this.draw();
      return;
    }
    if (this.targetFps <= 0 || this.rafId !== null) return;
    if (typeof requestAnimationFrame !== "function") {
      this.draw();
      return;
    }
    let lastTs = 0;
    const loop = (ts: number): void => {
      if (this.paused) return;
      const interval = 1000 / Math.max(1, this.targetFps);
      if (ts - lastTs >= interval) {
        lastTs = ts;
        this.phase = (this.phase + 0.04) % (Math.PI * 2);
        this.draw();
      }
      this.rafId = requestAnimationFrame(loop);
    };
    this.rafId = requestAnimationFrame(loop);
  }

  stop(): void {
    if (this.rafId !== null && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
  }

  draw(): void {
    const ctx = this.canvas.getContext("2d");
    if (!ctx) return;

    const w = this.canvas.width || this.layout.width;
    const h = this.canvas.height || this.layout.height;
    ctx.clearRect(0, 0, w, h);

    ctx.save();
    ctx.translate(this.panX, this.panY);
    ctx.scale(this.zoom, this.zoom);

    // Draw Island Terrain
    ctx.fillStyle = "#166534";
    ctx.strokeStyle = "#d97706";
    ctx.lineWidth = 6;
    ctx.beginPath();
    ctx.roundRect(140, 90, 960, 560, 42);
    ctx.fill();
    ctx.stroke();

    // Draw Flow Projectiles
    for (const p of this.layout.projectiles) {
      ctx.strokeStyle = p.color;
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(p.fromX, p.fromY);
      ctx.lineTo(p.toX, p.toY);
      ctx.stroke();

      const t = (Math.sin(this.phase) + 1) / 2;
      const px = p.fromX + (p.toX - p.fromX) * t;
      const py = p.fromY + (p.toY - p.fromY) * t;
      ctx.fillStyle = p.color;
      ctx.beginPath();
      ctx.arc(px, py, 5, 0, Math.PI * 2);
      ctx.fill();
    }

    // Draw Entities
    for (const ent of this.layout.entities) {
      ctx.fillStyle = ent.color;
      ctx.beginPath();
      ctx.arc(ent.x, ent.y, ent.radius, 0, Math.PI * 2);
      ctx.fill();

      ctx.strokeStyle = "#fef3c7";
      ctx.lineWidth = 2;
      ctx.stroke();

      // Monster HP Bar
      if (ent.kind === "monster" && typeof ent.hp === "number") {
        const bw = 54;
        const bx = ent.x - bw / 2;
        const by = ent.y - ent.radius - 12;
        ctx.fillStyle = "#111827";
        ctx.fillRect(bx, by, bw, 6);
        ctx.fillStyle = "#ef4444";
        ctx.fillRect(bx, by, Math.round(bw * ent.hp), 6);
      }

      if (ent.id === this.focusedId) {
        ctx.strokeStyle = "#38bdf8";
        ctx.lineWidth = 4;
        ctx.beginPath();
        ctx.arc(ent.x, ent.y, ent.radius + 7, 0, Math.PI * 2);
        ctx.stroke();
      }

      ctx.fillStyle = "#fef3c7";
      ctx.font = "bold 12px monospace";
      ctx.textAlign = "center";
      ctx.fillText(ent.label, ent.x, ent.y + ent.radius + 14);
    }

    ctx.restore();
  }
}
