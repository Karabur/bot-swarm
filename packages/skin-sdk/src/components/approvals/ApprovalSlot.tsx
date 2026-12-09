import { useEffect, useMemo, useRef, type ReactNode } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { ApprovalSlotRect, ApprovalSlotSubject, BotId, ProjectId } from "../../types.js";
import "./ApprovalSlot.css";
import { useApprovals } from "./approvals-store.js";

export interface ApprovalSlotProps {
  /** The Bot of the chat that is open here. */
  botId?: BotId | null;
  /** The Project of the chat or view that is open here. */
  projectId?: ProjectId | null;
  /** `true` in the Packages view. */
  packages?: boolean;
}

let slotCount = 0;

/**
 * The place where Core shows the approvals that belong to this view. The skin only reserves
 * the box: Core draws the approval panel over it, in its own window, which the skin cannot
 * read or click. The box has no height while nothing waits here.
 *
 * Put it where it does not scroll (above a composer, at the top of a view). A window has one
 * panel: when more than one mounted slot has something to show, the newest one gets it (a
 * drawer is in front of the chat under it).
 */
export function ApprovalSlot({ botId, projectId, packages }: ApprovalSlotProps): ReactNode {
  const client = useSkinClient();
  const approvals = useApprovals();
  const ref = useRef<HTMLDivElement>(null);
  const bot = botId ?? null;
  const project = projectId ?? null;
  const inPackages = packages === true;
  // A new subject is a new slot, so a height that Core sent for the old one does not apply.
  const slotId = useMemo(() => `slot_${++slotCount}_${bot ?? ""}_${project ?? ""}`, [bot, project, inPackages]);
  const height = approvals.slot?.slot_id === slotId ? approvals.slot.height : 0;

  useEffect(() => {
    const subject: ApprovalSlotSubject = { bot_id: bot, project_id: project, packages: inPackages };
    let sent: string | null = null;
    let frame = 0;
    // The box moves without any event (a drawer slides in, a panel is dragged), so its place
    // is read on each frame and sent when it changed.
    const report = (): void => {
      const el = ref.current;
      if (el) {
        const rect = visibleRect(el);
        const key = JSON.stringify(rect);
        if (key !== sent) {
          sent = key;
          void client.approval_slot_set({ slot_id: slotId, subject, rect }).catch(() => {});
        }
      }
      frame = requestAnimationFrame(report);
    };
    report();
    return () => {
      cancelAnimationFrame(frame);
      void client.approval_slot_clear({ slot_id: slotId }).catch(() => {});
    };
  }, [client, slotId, bot, project, inPackages]);

  return (
    <div
      ref={ref}
      className="bs-approval-slot"
      style={{ height }}
      data-waiting={height > 0}
      role="group"
      aria-label={height > 0 ? "Approvals that wait for you (shown by Bot Swarm Core)" : undefined}
    />
  );
}

/**
 * The place of `el` in the window, or `null` when something else is drawn over it (a popover,
 * a dialog): Core's panel is always above the skin, so it must hide then.
 */
function visibleRect(el: HTMLElement): ApprovalSlotRect | null {
  const box = el.getBoundingClientRect();
  const rect = { x: box.left, y: box.top, width: box.width, height: box.height };
  // Before Core gave the box a height there is nothing to cover.
  if (box.width < 1 || box.height < 1) return rect;
  const inset = 2;
  const points: Array<[number, number]> = [
    [box.left + box.width / 2, box.top + box.height / 2],
    [box.left + inset, box.top + inset],
    [box.right - inset, box.top + inset],
    [box.left + inset, box.bottom - inset],
    [box.right - inset, box.bottom - inset],
  ];
  for (const [x, y] of points) {
    const top = document.elementFromPoint(x, y);
    // A point outside the window has no element: that part is cut off, not covered.
    if (top && top !== el && !el.contains(top)) return null;
  }
  return rect;
}
