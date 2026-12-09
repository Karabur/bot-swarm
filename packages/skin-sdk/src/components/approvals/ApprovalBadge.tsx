import type { ReactNode } from "react";
import type { ApprovalSlotSubject } from "../../types.js";
import "./ApprovalSlot.css";
import { countWaitingApprovals, useApprovals } from "./approvals-store.js";

/**
 * A count of the approvals that wait in the context `subject` (the chat of a Bot, a Project,
 * the Packages view). Nothing when none waits. Put it on the control that opens that context.
 */
export function ApprovalBadge(subject: ApprovalSlotSubject): ReactNode {
  const count = countWaitingApprovals(useApprovals(), subject);
  if (count === 0) return null;
  const label = `${count} ${count === 1 ? "approval waits" : "approvals wait"} for you here`;
  return (
    <span className="bs-approval-badge" title={label} aria-label={label}>
      {count}
    </span>
  );
}
