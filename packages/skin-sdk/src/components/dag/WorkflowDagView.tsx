import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { DagStepView, SessionId } from "../../types.js";
import { DagGraph } from "./DagGraph.js";
import "./WorkflowDagView.css";

export interface WorkflowDagViewProps {
  /** The steps to draw. When there are none, the steps of `sessionId` are drawn. */
  steps?: DagStepView[];
  /** The session whose `dag_steps` are drawn when `steps` has none. */
  sessionId?: SessionId;
  /** The user clicked a step. */
  onSelectStep?: (step: DagStepView) => void;
}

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
