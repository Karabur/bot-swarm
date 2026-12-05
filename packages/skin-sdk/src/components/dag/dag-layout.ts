import type { DagStepView } from "../../types.js";

export const NODE_WIDTH = 156;
export const NODE_HEIGHT = 54;
const COLUMN_GAP = 52;
const ROW_GAP = 22;
const PADDING = 16;

export interface DagPoint {
  x: number;
  y: number;
}

export interface DagLayout {
  width: number;
  height: number;
  /** Top left corner of each step's node, by `step_id`. */
  positions: Map<string, DagPoint>;
}

/**
 * The column of each step: 0 for a step with no dependency, otherwise one more than its
 * deepest dependency. A dependency that is not in `steps` is ignored, and so is one that
 * closes a cycle.
 */
function stepDepths(steps: DagStepView[]): Map<string, number> {
  const byId = new Map(steps.map((step) => [step.step_id, step]));
  const depths = new Map<string, number>();

  const depthOf = (id: string, visiting: Set<string>): number => {
    const known = depths.get(id);
    if (known !== undefined) return known;
    if (visiting.has(id)) return 0;
    visiting.add(id);
    let depth = 0;
    for (const dep of byId.get(id)?.depends_on ?? []) {
      if (byId.has(dep)) depth = Math.max(depth, depthOf(dep, visiting) + 1);
    }
    visiting.delete(id);
    depths.set(id, depth);
    return depth;
  };

  for (const step of steps) depthOf(step.step_id, new Set());
  return depths;
}

/** Puts each step in the column of its depth; the steps of one column stack in list order. */
export function layoutDag(steps: DagStepView[]): DagLayout {
  const depths = stepDepths(steps);
  const rowsInColumn = new Map<number, number>();
  const positions = new Map<string, DagPoint>();

  for (const step of steps) {
    const column = depths.get(step.step_id) ?? 0;
    const row = rowsInColumn.get(column) ?? 0;
    rowsInColumn.set(column, row + 1);
    positions.set(step.step_id, {
      x: PADDING + column * (NODE_WIDTH + COLUMN_GAP),
      y: PADDING + row * (NODE_HEIGHT + ROW_GAP),
    });
  }

  const lastColumn = Math.max(0, ...rowsInColumn.keys());
  const rows = Math.max(1, ...rowsInColumn.values());
  return {
    width: PADDING * 2 + (lastColumn + 1) * NODE_WIDTH + lastColumn * COLUMN_GAP,
    height: PADDING * 2 + rows * NODE_HEIGHT + (rows - 1) * ROW_GAP,
    positions,
  };
}

/** A curve from the right side of the node at `from` to the left side of the node at `to`. */
export function edgePath(from: DagPoint, to: DagPoint): string {
  const x1 = from.x + NODE_WIDTH;
  const y1 = from.y + NODE_HEIGHT / 2;
  const x2 = to.x;
  const y2 = to.y + NODE_HEIGHT / 2;
  const cx = (x1 + x2) / 2;
  return `M ${x1} ${y1} C ${cx} ${y1}, ${cx} ${y2}, ${x2} ${y2}`;
}

/** A small arc above the node at `at`: the mark of a step that ran more than once. */
export function loopPath(at: DagPoint): string {
  const x = at.x + NODE_WIDTH / 2;
  const y = at.y;
  return `M ${x - 18} ${y} C ${x - 18} ${y - 18}, ${x + 18} ${y - 18}, ${x + 18} ${y}`;
}
