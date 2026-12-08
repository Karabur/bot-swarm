import { useId, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { DagStepStatus, DagStepView, SessionId } from "../../types.js";
import {
  NODE_HEIGHT,
  NODE_WIDTH,
  edgePath,
  layoutDag,
  loopPath,
  type DagPoint,
} from "./dag-layout.js";
import "./WorkflowDagView.css";

export interface WorkflowDagViewProps {
  /** The steps to draw. When there are none, the steps of `sessionId` are drawn. */
  steps?: DagStepView[];
  /** The session whose `dag_steps` are drawn when `steps` has none. */
  sessionId?: SessionId;
  /** The user clicked a step. */
  onSelectStep?: (step: DagStepView) => void;
}

const STATUS_COLORS: Record<DagStepStatus, string> = {
  pending: "#475467",
  running: "#5b8cff",
  completed: "#3ecf8e",
  failed: "#f05a5a",
  skipped: "#98a2b3",
};

const EDGE_COLOR = "#667085";
const LOOP_COLOR = "#f5a623";
const MAX_LABEL_LENGTH = 20;

/** The steps of a workflow as a graph, with the state of each step. */
export function WorkflowDagView(props: WorkflowDagViewProps): ReactNode {
  const world = useWorld();
  const ownSteps = props.steps ?? [];
  const steps =
    ownSteps.length > 0 || !props.sessionId
      ? ownSteps
      : (world.getSession(props.sessionId)?.dag_steps ?? []);

  return (
    <div className="bs-root bs-panel bs-col bs-dag">
      <div className="bs-header">
        <h3 className="bs-title">Workflow DAG</h3>
        <span className="bs-badge">{`${steps.length} steps`}</span>
      </div>
      {steps.length === 0 ? (
        <div className="bs-muted">No workflow steps.</div>
      ) : (
        <div className="bs-dag-wrap">
          <DagGraph steps={steps} onSelectStep={props.onSelectStep} />
        </div>
      )}
    </div>
  );
}

function DagGraph({
  steps,
  onSelectStep,
}: {
  steps: DagStepView[];
  onSelectStep?: (step: DagStepView) => void;
}): ReactNode {
  const { width, height, positions } = layoutDag(steps);
  const arrowId = `bs-dag-arrow-${useId().replace(/[^\w-]/g, "")}`;

  return (
    <svg
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      role="img"
      aria-label="Workflow DAG graph"
    >
      <defs>
        <marker id={arrowId} markerWidth={8} markerHeight={6} refX={7} refY={3} orient="auto">
          <path d="M0,0 L8,3 L0,6 Z" fill={EDGE_COLOR} />
        </marker>
      </defs>
      {steps.map((step) => (
        <StepEdges key={step.step_id} step={step} positions={positions} arrowId={arrowId} />
      ))}
      {steps.map((step) => (
        <StepNode
          key={step.step_id}
          step={step}
          at={positions.get(step.step_id)}
          onSelect={() => onSelectStep?.(step)}
        />
      ))}
    </svg>
  );
}

function StepEdges({
  step,
  positions,
  arrowId,
}: {
  step: DagStepView;
  positions: Map<string, DagPoint>;
  arrowId: string;
}): ReactNode {
  const to = positions.get(step.step_id);
  if (!to) return null;
  return (
    <>
      {step.depends_on.map((depId) => {
        const from = positions.get(depId);
        return (
          from && (
            <path
              key={depId}
              d={edgePath(from, to)}
              fill="none"
              stroke={EDGE_COLOR}
              strokeWidth={1.6}
              markerEnd={`url(#${arrowId})`}
              data-edge={`${depId}->${step.step_id}`}
            />
          )
        );
      })}
      {step.iteration > 1 && (
        <path
          d={loopPath(to)}
          fill="none"
          stroke={LOOP_COLOR}
          strokeWidth={1.4}
          strokeDasharray="3 2"
          data-loop-step={step.step_id}
        />
      )}
    </>
  );
}

function StepNode({
  step,
  at,
  onSelect,
}: {
  step: DagStepView;
  at?: DagPoint;
  onSelect: () => void;
}): ReactNode {
  if (!at) return null;
  const label =
    step.label.length > MAX_LABEL_LENGTH
      ? `${step.label.slice(0, MAX_LABEL_LENGTH - 1)}…`
      : step.label;
  return (
    <g
      className="bs-dag-node"
      data-step-id={step.step_id}
      data-status={step.status}
      onClick={onSelect}
    >
      <rect
        className="bs-dag-box"
        x={at.x}
        y={at.y}
        width={NODE_WIDTH}
        height={NODE_HEIGHT}
        rx={8}
        stroke={STATUS_COLORS[step.status] ?? STATUS_COLORS.pending}
        strokeWidth={step.status === "running" ? 2.2 : 1.5}
      />
      <text className="bs-dag-label" x={at.x + 10} y={at.y + 22}>
        {label}
      </text>
      <text className="bs-dag-sub" x={at.x + 10} y={at.y + 40}>
        {step.iteration > 0 ? `${step.status} · iter ${step.iteration}` : step.status}
      </text>
    </g>
  );
}
