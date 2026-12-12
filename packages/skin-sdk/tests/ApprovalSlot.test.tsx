// The approval slot and the badges. A skin reserves a place and shows counts; it never gets
// an approval's content and has no call that answers one.
import { act, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApprovalBadge } from "../src/components/approvals/ApprovalBadge.js";
import { ApprovalSlot } from "../src/components/approvals/ApprovalSlot.js";
import { approvalBelongsTo } from "../src/components/approvals/approvals-store.js";
import { BotRoster } from "../src/components/BotRoster.js";
import { SkinSdkClient } from "../src/ipc.js";
import type { ApprovalsState, WaitingApproval } from "../src/types.js";
import { callsOf, createTestSdk, need, renderWithSdk } from "./harness.js";

const item = (bot_id: string | null, project_id: string | null): WaitingApproval => ({
  kind: "self_update",
  bot_id,
  project_id,
});

/** Gives the slot element a place in the window (happy-dom has no layout). */
function placeSlots(rect: { left: number; top: number; width: number; height: number }): void {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    const box = this.classList.contains("bs-approval-slot")
      ? { ...rect, height: this.style.height ? parseFloat(this.style.height) : 0 }
      : { left: 0, top: 0, width: 0, height: 0 };
    return {
      ...box,
      x: box.left,
      y: box.top,
      right: box.left + box.width,
      bottom: box.top + box.height,
      toJSON: () => box,
    } as DOMRect;
  });
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("approvalBelongsTo", () => {
  it("follows Core's rule: the Bot, then the Project, then Packages", () => {
    const chat = { bot_id: "b1", project_id: "p1" };
    expect(approvalBelongsTo(item("b1", "p1"), chat)).toBe(true);
    expect(approvalBelongsTo(item("b1", null), chat)).toBe(true);
    expect(approvalBelongsTo(item("b1", "p2"), chat)).toBe(false);
    expect(approvalBelongsTo(item("b2", "p1"), chat)).toBe(false);
    expect(approvalBelongsTo(item(null, "p1"), chat)).toBe(true);
    expect(approvalBelongsTo(item(null, "p1"), { project_id: "p2" })).toBe(false);
    expect(approvalBelongsTo(item(null, null), chat)).toBe(false);
    expect(approvalBelongsTo(item(null, null), { packages: true })).toBe(true);
    expect(approvalBelongsTo(item("b1", null), { packages: true })).toBe(false);
  });
});

describe("<ApprovalSlot>", () => {
  it("reserves its place for the subject, takes its height from Core, and gives the place back", async () => {
    const sdk = createTestSdk();
    placeSlots({ left: 240, top: 500, width: 600, height: 0 });
    vi.spyOn(document, "elementFromPoint").mockImplementation(() =>
      document.querySelector(".bs-approval-slot"),
    );
    const view = renderWithSdk(<ApprovalSlot botId="bot_main" projectId="proj_acme" />, sdk);
    const slot = need<HTMLElement>(view.container, ".bs-approval-slot");
    expect(slot.style.height).toBe("0px");

    await waitFor(() => expect(callsOf(sdk, "approval_slot_set")).toHaveLength(1));
    const first = callsOf(sdk, "approval_slot_set")[0] as {
      slot_id: string;
      subject: unknown;
      rect: unknown;
    };
    expect(first.subject).toEqual({ bot_id: "bot_main", project_id: "proj_acme", packages: false });
    expect(first.rect).toEqual({ x: 240, y: 500, width: 600, height: 0 });

    // Core has something for this slot: the box gets the height, and reports its new place.
    const state: ApprovalsState = {
      waiting: [item("bot_main", "proj_acme")],
      slot: { slot_id: first.slot_id, height: 96 },
    };
    act(() => sdk.transport.emitEvent("bs://approvals", state));
    expect(slot.style.height).toBe("96px");
    await waitFor(() =>
      expect(callsOf(sdk, "approval_slot_set").at(-1)?.rect).toEqual({
        x: 240,
        y: 500,
        width: 600,
        height: 96,
      }),
    );

    // A height for another slot does not apply here.
    act(() =>
      sdk.transport.emitEvent("bs://approvals", { ...state, slot: { slot_id: "other", height: 300 } }),
    );
    expect(slot.style.height).toBe("0px");

    view.unmount();
    expect(callsOf(sdk, "approval_slot_clear")).toEqual([{ slot_id: first.slot_id }]);
  });

  it("reports no place while something of the skin covers the slot", async () => {
    const sdk = createTestSdk();
    placeSlots({ left: 0, top: 400, width: 500, height: 0 });
    let covered = false;
    const popover = document.createElement("div");
    vi.spyOn(document, "elementFromPoint").mockImplementation(() =>
      covered ? popover : document.querySelector(".bs-approval-slot"),
    );
    renderWithSdk(<ApprovalSlot packages />, sdk);
    await waitFor(() => expect(callsOf(sdk, "approval_slot_set")).toHaveLength(1));
    const slotId = (callsOf(sdk, "approval_slot_set")[0] as { slot_id: string }).slot_id;
    act(() =>
      sdk.transport.emitEvent("bs://approvals", {
        waiting: [item(null, null)],
        slot: { slot_id: slotId, height: 80 },
      }),
    );
    await waitFor(() =>
      expect(callsOf(sdk, "approval_slot_set").at(-1)?.rect).toMatchObject({ height: 80 }),
    );

    covered = true;
    await waitFor(() => expect(callsOf(sdk, "approval_slot_set").at(-1)?.rect).toBeNull());
    covered = false;
    await waitFor(() =>
      expect(callsOf(sdk, "approval_slot_set").at(-1)?.rect).toMatchObject({ height: 80 }),
    );
  });
});

describe("approval badges", () => {
  it("counts what waits in a context, and shows nothing when nothing waits", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke(
      "approvals_state",
      (): ApprovalsState => ({
        waiting: [item("bot_main", "proj_acme"), item("bot_main", null), item(null, null)],
        slot: null,
      }),
    );
    const view = renderWithSdk(
      <>
        <span data-testid="bot">
          <ApprovalBadge bot_id="bot_main" project_id="proj_acme" />
        </span>
        <span data-testid="other">
          <ApprovalBadge bot_id="bot_reviewer" project_id="proj_acme" />
        </span>
        <span data-testid="packages">
          <ApprovalBadge packages />
        </span>
      </>,
      sdk,
    );
    await waitFor(() => expect(view.getByTestId("bot").textContent).toBe("2"));
    expect(view.getByTestId("other").textContent).toBe("");
    expect(view.getByTestId("packages").textContent).toBe("1");
  });

  it("marks the Bot in the roster whose chat has something waiting", async () => {
    const sdk = createTestSdk();
    const view = renderWithSdk(<BotRoster focusProjectId="proj_acme" />, sdk);
    expect(view.container.querySelector(".bs-approval-badge")).toBeNull();
    act(() =>
      sdk.transport.emitEvent("bs://approvals", {
        waiting: [item("bot_reviewer", "proj_acme")],
        slot: null,
      }),
    );
    await waitFor(() =>
      expect(
        need(view.container, '[data-bot-id="bot_reviewer"] .bs-approval-badge').textContent,
      ).toBe("1"),
    );
    expect(view.container.querySelector('[data-bot-id="bot_main"] .bs-approval-badge')).toBeNull();
  });
});

describe("SkinSdkClient", () => {
  it("has no call that reads or answers an approval", () => {
    const names = Object.getOwnPropertyNames(SkinSdkClient.prototype);
    const about = names.filter((name) => /approv|self_update|access_|config_trust/.test(name));
    expect(about.sort()).toEqual(["approval_slot_clear", "approval_slot_set", "approvals_state"]);
  });
});
