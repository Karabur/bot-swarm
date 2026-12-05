import { act, fireEvent } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { WorkflowDagView } from "../src/components/dag/WorkflowDagView.js";
import type { DagStepView } from "../src/types.js";
import { createTestSdk, renderWithSdk } from "./harness.js";

const BRANCHED: DagStepView[] = [
  { step_id: "init", label: "Init", status: "completed", depends_on: [], iteration: 1 },
  { step_id: "lint", label: "Lint", status: "completed", depends_on: ["init"], iteration: 1 },
  { step_id: "test", label: "Test Loop", status: "running", depends_on: ["init"], iteration: 3 },
  { step_id: "ship", label: "Ship", status: "pending", depends_on: ["lint", "test"], iteration: 0 },
];


describe("<WorkflowDagView>", () => {
  it("draws branched and looping steps as SVG", () => {
    const sdk = createTestSdk();
    const { container, getByRole } = renderWithSdk(<WorkflowDagView steps={BRANCHED} />, sdk);

    const svg = getByRole("img", { name: "Workflow DAG graph" });
    expect(svg.tagName.toLowerCase()).toBe("svg");
    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(4);
    expect(container.querySelector('[data-edge="init->lint"]')).toBeTruthy();
    expect(container.querySelector('[data-edge="test->ship"]')).toBeTruthy();
    expect(container.querySelector('[data-loop-step="test"]')).toBeTruthy();
    // Only a step that ran more than once has a loop mark.
    expect(container.querySelectorAll("[data-loop-step]")).toHaveLength(1);
    expect(container.textContent).toContain("4 steps");
  });

  it("puts each step one column after its deepest dependency", () => {
    const sdk = createTestSdk();
    const { container, getByRole } = renderWithSdk(<WorkflowDagView steps={BRANCHED} />, sdk);
    const x = (id: string): string | null | undefined =>
      container.querySelector(`[data-step-id="${id}"] rect`)?.getAttribute("x");
    const y = (id: string): string | null | undefined =>
      container.querySelector(`[data-step-id="${id}"] rect`)?.getAttribute("y");

    // Three columns of 156 with two gaps of 52; two rows of 54 with one gap of 22; 16 around.
    const svg = getByRole("img");
    expect(svg.getAttribute("width")).toBe("604");
    expect(svg.getAttribute("height")).toBe("162");
    expect(x("init")).toBe("16");
    expect(x("lint")).toBe(x("test"));
    expect(x("lint")).toBe("224");
    expect(y("lint")).toBe("16");
    expect(y("test")).toBe("92");
    expect(x("ship")).toBe("432");
  });

  it("shows the state and the iteration of a step, and shortens a long label", () => {
    const sdk = createTestSdk();
    const steps: DagStepView[] = [
      {
        step_id: "long",
        label: "A label of more than twenty characters",
        status: "failed",
        depends_on: [],
        iteration: 2,
      },
      { step_id: "new", label: "New", status: "pending", depends_on: ["long"], iteration: 0 },
    ];
    const { container } = renderWithSdk(<WorkflowDagView steps={steps} />, sdk);
    const texts = (id: string): (string | null)[] =>
      Array.from(container.querySelectorAll(`[data-step-id="${id}"] text`)).map((t) => t.textContent);

    expect(container.querySelector('[data-step-id="long"]')?.getAttribute("data-status")).toBe("failed");
    expect(texts("long")).toEqual(["A label of more tha…", "failed · iter 2"]);
    expect(texts("new")).toEqual(["New", "pending"]);
  });

  it("reports the step that the user clicks", () => {
    const sdk = createTestSdk();
    const onSelectStep = vi.fn();
    const { container } = renderWithSdk(
      <WorkflowDagView steps={BRANCHED} onSelectStep={onSelectStep} />,
      sdk,
    );
    fireEvent.click(container.querySelector('[data-step-id="test"]')!);
    expect(onSelectStep).toHaveBeenCalledTimes(1);
    expect(onSelectStep).toHaveBeenCalledWith(BRANCHED[2]);
  });

  it("draws the steps of `sessionId` when it gets no steps, and follows the World", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<WorkflowDagView sessionId="sess_task_1" />, sdk);
    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(3);
    expect(container.querySelector('[data-edge="edit->test"]')).toBeTruthy();

    const snapshot = sdk.store.getSnapshot();
    act(() =>
      sdk.store.loadSnapshot({
        ...snapshot,
        sessions: snapshot.sessions.map((s) => ({ ...s, dag_steps: s.dag_steps.slice(0, 1) })),
      }),
    );
    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(1);
  });

  it("says so when there are no steps", () => {
    const sdk = createTestSdk();
    const { container, queryByRole } = renderWithSdk(<WorkflowDagView sessionId="sess_chat_1" />, sdk);
    expect(container.textContent).toContain("0 steps");
    expect(container.textContent).toContain("No workflow steps.");
    expect(queryByRole("img")).toBeNull();
  });

  it("draws steps that depend on each other in a cycle", () => {
    const sdk = createTestSdk();
    const steps: DagStepView[] = [
      { step_id: "a", label: "A", status: "running", depends_on: ["b"], iteration: 1 },
      { step_id: "b", label: "B", status: "pending", depends_on: ["a", "gone"], iteration: 1 },
    ];
    const { container } = renderWithSdk(<WorkflowDagView steps={steps} />, sdk);
    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(2);
    // A dependency that is not in the list gets no edge.
    expect(container.querySelector('[data-edge="gone->b"]')).toBeNull();
  });

  it("gives each graph its own arrowhead id", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(
      <>
        <WorkflowDagView steps={BRANCHED} />
        <WorkflowDagView steps={BRANCHED} />
      </>,
      sdk,
    );
    const ids = Array.from(container.querySelectorAll("marker")).map((m) => m.id);
    expect(new Set(ids).size).toBe(2);
    const edge = container.querySelector('[data-edge="init->lint"]');
    expect(edge?.getAttribute("marker-end")).toBe(`url(#${ids[0]})`);
  });
});
