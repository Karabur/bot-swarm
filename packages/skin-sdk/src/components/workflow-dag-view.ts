import { BsElement } from "../base-element.js";
import type { DagStepStatus, DagStepView, SessionId } from "../types.js";
import { clearElement, el, svgEl } from "../utils/dom.js";

const EXTRA_CSS = `
.bs-dag-wrap {
  overflow-x: auto;
  background: var(--bs-bg, #0f1117);
  border: 1px solid var(--bs-border, #2c3344);
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  padding: 8px;
}
.bs-dag-node { cursor: pointer; }
.bs-dag-label {
  fill: var(--bs-text, #eef1f7);
  font-size: 11px;
  font-family: var(--bs-font-sans, sans-serif);
}
.bs-dag-sub {
  fill: var(--bs-text-muted, #98a2b3);
  font-size: 10px;
  font-family: var(--bs-font-mono, monospace);
}
`;

const STATUS_COLORS: Record<DagStepStatus, string> = {
  pending: "#475467",
  running: "#5b8cff",
  completed: "#3ecf8e",
  failed: "#f05a5a",
  skipped: "#98a2b3",
};

/** `<bs-workflow-dag-view>` — interactive SVG DAG renderer for `WorldSession.dag_steps`. */
export class BsWorkflowDagView extends BsElement {
  static readonly tagName = "bs-workflow-dag-view";

  private _steps: DagStepView[] = [];
  private _sessionId?: SessionId;

  constructor() {
    super(EXTRA_CSS);
  }

  get steps(): DagStepView[] {
    return this._steps;
  }

  set steps(val: DagStepView[]) {
    this._steps = [...val];
    this.render();
  }

  get sessionId(): SessionId | undefined {
    return this._sessionId;
  }

  set sessionId(val: SessionId | undefined) {
    this._sessionId = val;
    this.render();
  }

  private resolveSteps(): DagStepView[] {
    if (this._steps.length > 0) return this._steps;
    if (this._sessionId) {
      return this.store.getSession(this._sessionId)?.dag_steps ?? [];
    }
    return [];
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const steps = this.resolveSteps();
    const panel = el("div", { className: "bs-panel bs-col" });
    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: "Workflow DAG" }),
        el("span", { className: "bs-badge", text: `${steps.length} steps` }),
      ]),
    );

    if (steps.length === 0) {
      panel.appendChild(el("div", { className: "bs-muted", text: "No workflow steps." }));
      this.bodyEl.appendChild(panel);
      return;
    }

    // Assign topological columns (x layer) & rows (y lane)
    const stepMap = new Map(steps.map((s) => [s.step_id, s]));
    const depth = new Map<string, number>();

    const computeDepth = (id: string, visiting: Set<string>): number => {
      const cached = depth.get(id);
      if (cached !== undefined) return cached;
      if (visiting.has(id)) return 0;
      visiting.add(id);
      const step = stepMap.get(id);
      let d = 0;
      if (step) {
        for (const dep of step.depends_on) {
          if (stepMap.has(dep)) {
            d = Math.max(d, computeDepth(dep, visiting) + 1);
          }
        }
      }
      visiting.delete(id);
      depth.set(id, d);
      return d;
    };

    for (const s of steps) {
      computeDepth(s.step_id, new Set());
    }

    const columns = new Map<number, DagStepView[]>();
    let maxCol = 0;
    for (const s of steps) {
      const col = depth.get(s.step_id) ?? 0;
      maxCol = Math.max(maxCol, col);
      const arr = columns.get(col) ?? [];
      arr.push(s);
      columns.set(col, arr);
    }

    const nodeW = 156;
    const nodeH = 54;
    const colGap = 52;
    const rowGap = 22;
    const pad = 16;

    const maxRows = Math.max(
      1,
      ...Array.from(columns.values()).map((c) => c.length),
    );
    const svgW = pad * 2 + (maxCol + 1) * nodeW + maxCol * colGap;
    const svgH = pad * 2 + maxRows * nodeH + (maxRows - 1) * rowGap;

    const positions = new Map<string, { x: number; y: number }>();
    for (const [col, colSteps] of columns.entries()) {
      for (let row = 0; row < colSteps.length; row++) {
        positions.set(colSteps[row].step_id, {
          x: pad + col * (nodeW + colGap),
          y: pad + row * (nodeH + rowGap),
        });
      }
    }

    const svg = svgEl("svg", {
      width: svgW,
      height: svgH,
      viewBox: `0 0 ${svgW} ${svgH}`,
      role: "img",
      "aria-label": "Workflow DAG graph",
    });

    const defs = svgEl("defs", {}, [
      svgEl(
        "marker",
        {
          id: "bs-dag-arrow",
          markerWidth: 8,
          markerHeight: 6,
          refX: 7,
          refY: 3,
          orient: "auto",
        },
        [svgEl("path", { d: "M0,0 L8,3 L0,6 Z", fill: "#667085" })],
      ),
    ]);
    svg.appendChild(defs);

    // Draw dependency edges
    for (const step of steps) {
      const to = positions.get(step.step_id);
      if (!to) continue;
      for (const depId of step.depends_on) {
        const from = positions.get(depId);
        if (!from) continue;
        const x1 = from.x + nodeW;
        const y1 = from.y + nodeH / 2;
        const x2 = to.x;
        const y2 = to.y + nodeH / 2;
        const cx = (x1 + x2) / 2;
        svg.appendChild(
          svgEl("path", {
            d: `M ${x1} ${y1} C ${cx} ${y1}, ${cx} ${y2}, ${x2} ${y2}`,
            fill: "none",
            stroke: "#667085",
            "stroke-width": 1.6,
            "marker-end": "url(#bs-dag-arrow)",
            "data-edge": `${depId}->${step.step_id}`,
          }),
        );
      }
      // Loop indicator self-arc when iteration > 1
      if (step.iteration > 1) {
        const lx = to.x + nodeW / 2;
        const ly = to.y;
        svg.appendChild(
          svgEl("path", {
            d: `M ${lx - 18} ${ly} C ${lx - 18} ${ly - 18}, ${lx + 18} ${ly - 18}, ${lx + 18} ${ly}`,
            fill: "none",
            stroke: "#f5a623",
            "stroke-width": 1.4,
            "stroke-dasharray": "3 2",
            "data-loop-step": step.step_id,
          }),
        );
      }
    }

    // Draw step nodes
    for (const step of steps) {
      const pos = positions.get(step.step_id);
      if (!pos) continue;
      const stroke = STATUS_COLORS[step.status] ?? "#475467";
      const g = svgEl("g", {
        class: "bs-dag-node",
        "data-step-id": step.step_id,
        "data-status": step.status,
      });
      g.addEventListener("click", () => {
        this.emitEvent("bs-dag-step-select", { step });
      });

      g.appendChild(
        svgEl("rect", {
          x: pos.x,
          y: pos.y,
          width: nodeW,
          height: nodeH,
          rx: 8,
          fill: "#171a23",
          style: "fill: var(--bs-surface, #171a23)",
          stroke,
          "stroke-width": step.status === "running" ? 2.2 : 1.5,
        }),
      );

      const title = svgEl("text", {
        x: pos.x + 10,
        y: pos.y + 22,
        class: "bs-dag-label",
      });
      title.textContent =
        step.label.length > 20 ? `${step.label.slice(0, 19)}…` : step.label;
      g.appendChild(title);

      const sub = svgEl("text", {
        x: pos.x + 10,
        y: pos.y + 40,
        class: "bs-dag-sub",
      });
      sub.textContent =
        step.iteration > 0
          ? `${step.status} · iter ${step.iteration}`
          : step.status;
      g.appendChild(sub);

      svg.appendChild(g);
    }

    panel.appendChild(el("div", { className: "bs-dag-wrap" }, [svg]));
    this.bodyEl.appendChild(panel);
  }
}
