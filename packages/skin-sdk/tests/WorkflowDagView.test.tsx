import { fireEvent } from "@testing-library/react";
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
  it("lays out branched and looping steps by dependency depth and reports clicks", () => {
    const sdk = createTestSdk();
    const onSelectStep = vi.fn();
    const { container } = renderWithSdk(
      <WorkflowDagView steps={BRANCHED} onSelectStep={onSelectStep} />,
      sdk,
    );

    const pos = (id: string) => {
      const rect = container.querySelector(`[data-step-id="${id}"] rect`)!;
      return { x: Number(rect.getAttribute("x")), y: Number(rect.getAttribute("y")) };
    };

    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(4);
    expect(container.querySelector('[data-edge="init->lint"]')).toBeTruthy();
    expect(container.querySelector('[data-edge="test->ship"]')).toBeTruthy();
    expect(container.querySelectorAll("[data-loop-step]")).toHaveLength(1);
    expect(container.querySelector('[data-loop-step="test"]')).toBeTruthy();

    // Each step sits to the right of its deepest dependency; siblings stack vertically.
    expect(pos("init").x).toBeLessThan(pos("lint").x);
    expect(pos("lint").x).toBe(pos("test").x);
    expect(pos("lint").y).not.toBe(pos("test").y);
    expect(pos("test").x).toBeLessThan(pos("ship").x);

    fireEvent.click(container.querySelector('[data-step-id="test"]')!);
    expect(onSelectStep).toHaveBeenCalledWith(BRANCHED[2]);
  });

  it("shows step state, iteration, and truncates long labels", () => {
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
    const texts = (id: string) =>
      Array.from(container.querySelectorAll(`[data-step-id="${id}"] text`)).map((t) => t.textContent);

    expect(texts("long")).toEqual(["A label of more tha…", "failed · iter 2"]);
    expect(texts("new")).toEqual(["New", "pending"]);
  });

  it("reads steps from `sessionId` when no steps prop is given", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<WorkflowDagView sessionId="sess_task_1" />, sdk);
    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(3);
    expect(container.querySelector('[data-edge="edit->test"]')).toBeTruthy();
  });

  it("handles cyclic and missing dependencies without crashing", () => {
    const sdk = createTestSdk();
    const steps: DagStepView[] = [
      { step_id: "a", label: "A", status: "running", depends_on: ["b"], iteration: 1 },
      { step_id: "b", label: "B", status: "pending", depends_on: ["a", "gone"], iteration: 1 },
    ];
    const { container } = renderWithSdk(<WorkflowDagView steps={steps} />, sdk);
    expect(container.querySelectorAll("[data-step-id]")).toHaveLength(2);
    expect(container.querySelector('[data-edge="gone->b"]')).toBeNull();
  });
});
