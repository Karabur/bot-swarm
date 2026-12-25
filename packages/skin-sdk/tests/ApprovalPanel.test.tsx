// The approval panel and the badges. The panel shows the items that wait in its context and
// answers them with the approval calls; Core checks each decision again.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ApprovalBadge } from "../src/components/approvals/ApprovalBadge.js";
import { ApprovalPanel, DecisionReview, type DecisionRef } from "../src/components/approvals/ApprovalPanel.js";
import { approvalBelongsTo } from "../src/components/approvals/approvals-store.js";
import { approvalKey } from "../src/components/approvals/use-approval-panel.js";
import { CrewSidebar } from "../src/components/crew/CrewSidebar.js";
import type {
  AccessRequestView,
  ApprovalKind,
  ApprovalsState,
  BrowserTakeoverView,
  McpRequestView,
  PackageChangeItem,
  PendingConfigTrustItem,
  SelfUpdateView,
  WaitingApproval,
} from "../src/types.js";
import { callsOf, createTestSdk, hostResult, need, renderWithSdk, type TestSdk } from "./harness.js";

const waiting = (
  key: string,
  kind: ApprovalKind,
  bot_id: string | null,
  project_id: string | null,
): WaitingApproval => ({ key, kind, bot_id, project_id });

const item = (bot_id: string | null, project_id: string | null): WaitingApproval =>
  waiting(`self-update:${bot_id ?? ""}${project_id ?? ""}`, "self_update", bot_id, project_id);

function packageItem(over: Partial<PackageChangeItem> = {}): PackageChangeItem {
  return { ...hostResult<PackageChangeItem[]>("approval_list_pending")[0]!, ...over };
}

function configItem(over: Partial<PendingConfigTrustItem> = {}): PendingConfigTrustItem {
  return { ...hostResult<PendingConfigTrustItem[]>("config_trust_list_pending")[0]!, ...over };
}

function accessItem(over: Partial<AccessRequestView> = {}): AccessRequestView {
  return { ...hostResult<AccessRequestView[]>("access_requests_pending")[0]!, ...over };
}

function takeoverItem(over: Partial<BrowserTakeoverView> = {}): BrowserTakeoverView {
  return { ...hostResult<BrowserTakeoverView[]>("browser_takeovers_pending")[0]!, ...over };
}

/** Core says that `items` wait. */
function announce(sdk: TestSdk, items: WaitingApproval[]): void {
  act(() => sdk.transport.emitEvent("bs://approvals", { waiting: items } satisfies ApprovalsState));
}

/** The card `index` of the panel. A large decision first shows a summary: this opens it. */
function openRow(container: HTMLElement, index = 0): HTMLElement {
  const row = container.querySelectorAll<HTMLElement>(".bs-approval-row")[index];
  if (!row) throw new Error(`no card ${index}`);
  const review = row.querySelector('[data-action="review"]');
  if (review) fireEvent.click(review);
  return row;
}

function button(root: ParentNode, text: string): HTMLButtonElement {
  const found = [...root.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent?.trim() === text,
  );
  if (!found) throw new Error(`no button "${text}"`);
  return found;
}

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

describe("approvalKey", () => {
  it("makes the keys that Core makes in approval_inbox.rs", () => {
    expect(approvalKey("package", packageItem({ req_id: "chg_9" }))).toBe("package:chg_9");
    expect(approvalKey("config", configItem({ config_path: "/p/bot.toml", sha256: "ff" }))).toBe(
      "config:/p/bot.toml:ff",
    );
    expect(approvalKey("access", accessItem({ id: "acc_2" }))).toBe("access:acc_2");
    expect(approvalKey("browser_takeover", takeoverItem({ request_id: "bto_9" }))).toBe(
      "browser-takeover:bto_9",
    );
    const view = hostResult<SelfUpdateView[]>("self_update_list")[0]!;
    expect(approvalKey("self_update", view)).toBe(`self-update:${view.request.id}`);
  });
});

describe("<ApprovalPanel>", () => {
  it("shows nothing and reads nothing while nothing waits here", async () => {
    const sdk = createTestSdk();
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [waiting("package:chg_x", "package", "bot_other", null)]);
    await waitFor(() => expect(callsOf(sdk, "approvals_state")).toHaveLength(1));
    expect(view.container.querySelector(".bs-approval-panel")).toBeNull();
    expect(callsOf(sdk, "approval_list_pending")).toHaveLength(0);
  });

  it("lists the items of its context only, and shows the Bot's words as text", async () => {
    const sdk = createTestSdk();
    const mine = packageItem({
      req_id: "chg_1",
      rationale: '<img src=x onerror="window.pwned=1"> make it blue',
      diff_text: "@@ -1 +1 @@\n-old\n+<b>new</b>",
    });
    const other = packageItem({ req_id: "chg_2", bot_id: "bot_other" });
    sdk.transport.onInvoke("approval_list_pending", () => [mine, other]);
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [
      waiting("package:chg_1", "package", "bot_main", null),
      waiting("package:chg_2", "package", "bot_other", null),
    ]);

    await waitFor(() => expect(view.container.querySelectorAll(".bs-approval-row")).toHaveLength(1));
    // Only the lists of the kinds that wait here are read.
    expect(callsOf(sdk, "config_trust_list_pending")).toHaveLength(0);
    const row = openRow(view.container);
    expect(row.querySelector(".bs-approval-kind")?.textContent).toBe("Package change");
    expect(row.querySelector("img")).toBeNull();
    expect(row.querySelector("b")).toBeNull();
    expect(need(row, ".bs-approval-quote blockquote").textContent).toBe(mine.rationale);
    expect(need(row, ".bs-approval-quote").textContent).toContain("Bot Swarm did not check them");
    expect(need(row, '[data-line="add"]').textContent).toBe("+<b>new</b>\n");
    expect(need(row, '[data-line="del"]').textContent).toBe("-old\n");
    expect(need(row, '.bs-approval-tag[data-tone="risk"]').textContent).toBe(
      "+net: api.example.com",
    );
  });

  it("approves with the note, keeps the buttons locked while Core decides, then lets the item go", async () => {
    const sdk = createTestSdk();
    let list = [packageItem({ req_id: "chg_1", requires_touchid: true })];
    let finish: (() => void) | null = null;
    sdk.transport.onInvoke("approval_list_pending", () => list);
    sdk.transport.onInvoke(
      "approval_resolve",
      () =>
        new Promise((resolve) => {
          finish = () => resolve({});
        }),
    );
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" />, sdk);
    announce(sdk, [waiting("package:chg_1", "package", "bot_main", "proj_a")]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    const row = openRow(view.container);

    fireEvent.change(need(row, "textarea"), { target: { value: " looks fine " } });
    const approve = button(row, "Allow this change (Touch ID)");
    fireEvent.click(approve);
    await waitFor(() => expect(callsOf(sdk, "approval_resolve")).toHaveLength(1));
    expect(callsOf(sdk, "approval_resolve")[0]).toEqual({
      req_id: "chg_1",
      approved: true,
      note: "looks fine",
    });
    expect(approve.disabled).toBe(true);
    expect(button(row, "Don't allow").disabled).toBe(true);

    // Core's event comes first: the card stays while the decision runs.
    list = [];
    announce(sdk, []);
    await waitFor(() => expect(callsOf(sdk, "approval_list_pending").length).toBeGreaterThan(0));
    expect(view.container.querySelector(".bs-approval-row")).not.toBeNull();

    await act(async () => finish?.());
    await waitFor(() => expect(view.container.querySelector(".bs-approval-panel")).toBeNull());
  });

  it("keeps a failed decision on the card, with the error, until the user reviews it again", async () => {
    const sdk = createTestSdk();
    const reviewed = configItem({ sha256: "aa" });
    let list = [reviewed];
    sdk.transport.onInvoke("config_trust_list_pending", () => list);
    sdk.transport.onInvoke("config_trust_resolve", () => {
      throw new Error("bot.toml changed after it was reviewed");
    });
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [waiting("config:/p/bot.toml:aa", "config", "bot_main", "proj_a")]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    const row = openRow(view.container);
    fireEvent.click(button(row, "Use these settings"));
    await waitFor(() => expect(row.querySelector('[role="alert"]')).not.toBeNull());
    expect(callsOf(sdk, "config_trust_resolve")[0]).toEqual({
      decision: {
        kind: "bot",
        project_id: "proj_a",
        bot_id: "bot_main",
        sha256: "aa",
        approved: true,
        note: null,
      },
    });
    expect(need(row, '[role="alert"]').textContent).toContain("changed after it was reviewed");
    expect(need(row, '[role="alert"]').textContent).toContain("Nothing was decided");
    expect(button(row, "Use these settings").disabled).toBe(false);

    // The file changed: a new hash is a new key. The old card waits for "Review again".
    list = [configItem({ sha256: "bb" })];
    announce(sdk, [waiting("config:/p/bot.toml:bb", "config", "bot_main", "proj_a")]);
    await waitFor(() => expect(view.container.querySelectorAll(".bs-approval-row")).toHaveLength(2));
    fireEvent.click(button(row, "Review again"));
    await waitFor(() => expect(view.container.querySelectorAll(".bs-approval-row")).toHaveLength(1));
    const fresh = openRow(view.container);
    expect(need(fresh, ".bs-approval-tag:last-child").textContent).toContain("sha256 bb");
  });

  it("cannot trust a config that does not parse", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("config_trust_list_pending", () => [
      configItem({ parse_error: "expected `=`" }),
    ]);
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [waiting("config:/p/bot.toml:ab12", "config", "bot_main", "proj_a")]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    const row = openRow(view.container);
    expect(button(row, "Use these settings").disabled).toBe(true);
    expect(row.textContent).toContain("Cannot use them as they are: expected `=`");
  });

  it("allows an access request for the chosen scope, and only denies one with no scope", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("access_requests_pending", () => [
      accessItem({ id: "acc_1" }),
      accessItem({ id: "acc_2", scopes: [], reason: "" }),
    ]);
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [
      waiting("access:acc_1", "access", "bot_main", "proj_a"),
      waiting("access:acc_2", "access", "bot_main", "proj_a"),
    ]);
    await waitFor(() => expect(view.container.querySelectorAll(".bs-approval-row")).toHaveLength(2));
    // The answers show at once. The first one is the narrowest permission.
    const [first, second] = view.container.querySelectorAll<HTMLElement>(".bs-approval-row");
    expect(need(first!, ".bs-approval-who").textContent).toContain("Main needs you");
    expect(need(first!, ".bs-approval-title").textContent).toBe("May I read ~/Documents?");
    expect(need(first!, ".bs-approval-quote").textContent).toContain("In the Bot's own words");
    expect(need(first!, ".bs-approval-actions button").textContent).toBe("Allow once");
    expect(first!.querySelector('[data-scope="bot"]')).toBeNull();
    fireEvent.click(button(first!, "More choices"));
    expect(button(first!, "Allow in this topic").disabled).toBe(false);
    fireEvent.click(button(first!, "Always for Main"));
    await waitFor(() => expect(callsOf(sdk, "access_resolve")).toHaveLength(1));
    expect(callsOf(sdk, "access_resolve")[0]).toEqual({
      request_id: "acc_1",
      approve: true,
      scope: "bot",
    });

    expect(second!.querySelector('[data-action="approve"]')).toBeNull();
    fireEvent.click(button(second!, "Don't allow"));
    await waitFor(() => expect(callsOf(sdk, "access_resolve")).toHaveLength(2));
    expect(callsOf(sdk, "access_resolve")[1]).toEqual({
      request_id: "acc_2",
      approve: false,
      scope: null,
    });
  });

  it("gives a large decision to the review, which shows all details and ends with the answer", async () => {
    const sdk = createTestSdk();
    let list = [packageItem({ req_id: "chg_1" })];
    sdk.transport.onInvoke("approval_list_pending", () => list);
    const onReview = vi.fn();
    const onDone = vi.fn();
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" onReview={onReview} />, sdk);
    announce(sdk, [waiting("package:chg_1", "package", "bot_main", null)]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    // The summary has the Bot's words, but no answer and no diff.
    expect(view.container.querySelector('[data-action="approve"]')).toBeNull();
    expect(view.container.querySelector(".bs-approval-diff")).toBeNull();
    fireEvent.click(need(view.container, '[data-action="review"]'));
    const decision = onReview.mock.calls[0]![0] as DecisionRef;
    expect(decision.key).toBe("package:chg_1");
    expect(view.container.querySelector(".bs-approval-diff")).toBeNull();

    view.rerender(<DecisionReview subject={decision.subject} decisionKey={decision.key} onDone={onDone} />);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-diff")).not.toBeNull());
    list = [];
    fireEvent.click(button(view.container, "Allow this change (Touch ID)"));
    await waitFor(() => expect(callsOf(sdk, "approval_resolve")).toHaveLength(1));
    announce(sdk, []);
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  });

  it("keeps an approved self-update on the panel with the result until the app restarts", async () => {
    const sdk = createTestSdk();
    const view0 = hostResult<SelfUpdateView[]>("self_update_list")[0]!;
    sdk.transport.onInvoke("self_update_list", () => [view0]);
    sdk.transport.onInvoke("self_update_resolve", () => ({
      request_id: view0.request.id,
      status: "installed",
      restarting: true,
      message: "Installed. Bot Swarm restarts now.",
    }));
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [waiting(`self-update:${view0.request.id}`, "self_update", "bot_main", "proj_a")]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    const row = openRow(view.container);
    expect(row.textContent).toContain("This update changes sensitive areas");
    fireEvent.click(button(row, "Install and restart"));
    await waitFor(() => expect(row.querySelector('[role="status"]')).not.toBeNull());
    expect(need(row, '[role="status"]').textContent).toContain("Bot Swarm restarts now");
    // The request no longer waits, but the card stays with the result.
    announce(sdk, []);
    await act(async () => {});
    expect(view.container.querySelector(".bs-approval-row")).not.toBeNull();
    expect(button(row, "Install and restart").disabled).toBe(true);
  });

  it("shows a browser takeover request, opens Core's takeover window, or cancels it", async () => {
    const sdk = createTestSdk();
    const pending = takeoverItem({
      request_id: "bto_1",
      reason: "Complete Cloudflare Turnstile and MFA",
      url: "https://staging.acme.com/login",
    });
    sdk.transport.onInvoke("browser_takeovers_pending", () => [pending]);
    sdk.transport.onInvoke("browser_takeover_open", () => ({ ...pending, status: "active" }));
    sdk.transport.onInvoke("browser_takeover_cancel", () => ({
      request_id: "bto_1",
      status: "cancelled",
      current_url: pending.url,
      user_note: "Cancelled by user",
    }));
    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [waiting("browser-takeover:bto_1", "browser_takeover", "bot_main", "proj_a")]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    const row = openRow(view.container);
    expect(row.querySelector(".bs-approval-kind")?.textContent).toBe("Browser takeover");
    expect(need(row, ".bs-approval-quote blockquote").textContent).toBe(pending.reason);

    fireEvent.click(button(row, "Take over"));
    await waitFor(() => expect(callsOf(sdk, "browser_takeover_open")).toHaveLength(1));
    expect(callsOf(sdk, "browser_takeover_open")[0]).toEqual({ request_id: "bto_1" });

    fireEvent.click(button(row, "Don't take over"));
    await waitFor(() => expect(callsOf(sdk, "browser_takeover_cancel")).toHaveLength(1));
    expect(callsOf(sdk, "browser_takeover_cancel")[0]).toEqual({ request_id: "bto_1" });
  });

  it("renders MCP server create and authorize cards and resolves them", async () => {
    const sdk = createTestSdk();
    const createReq: McpRequestView = {
      request_id: "mcpreq_create_1",
      kind: "create",
      session_id: "sess_1",
      bot_id: "bot_main",
      project_id: "proj_a",
      server_id: null,
      server_name: "linear",
      scope: "project",
      payload: {
        transport: { kind: "http", url: "https://mcp.linear.app/mcp" },
        auth_kind: "oauth2",
      },
      reason: "Need Linear issue lookup for this project.",
      status: "pending",
      user_note: null,
      created_at_ms: 1,
      resolved_at_ms: null,
    };
    const authReq: McpRequestView = {
      request_id: "mcpreq_auth_1",
      kind: "authorize",
      session_id: "sess_1",
      bot_id: "bot_main",
      project_id: "proj_a",
      server_id: "mcp_1",
      server_name: "linear",
      scope: "project",
      payload: {
        auth_kind: "oauth2",
        oauth_available: true,
      },
      reason: "Please sign in to Linear so I can read issues.",
      status: "pending",
      user_note: null,
      created_at_ms: 2,
      resolved_at_ms: null,
    };
    sdk.transport.onInvoke("mcp_requests_pending", () => [createReq, authReq]);
    sdk.transport.onInvoke("mcp_request_resolve", () => ({ ...createReq, status: "approved" }));
    sdk.transport.onInvoke("mcp_request_start_oauth", () => ({
      server_id: "mcp_1",
      authorize_url: "https://linear.app/oauth/authorize",
      redirect_uri: "http://127.0.0.1:9999/callback",
    }));

    const view = renderWithSdk(<ApprovalPanel botId="bot_main" projectId="proj_a" />, sdk);
    announce(sdk, [
      waiting("mcp-request:mcpreq_create_1", "mcp_request", "bot_main", "proj_a"),
      waiting("mcp-request:mcpreq_auth_1", "mcp_request", "bot_main", "proj_a"),
    ]);
    await waitFor(() =>
      expect(view.container.querySelectorAll(".bs-approval-row")).toHaveLength(2),
    );

    const createRow = openRow(view.container, 0);
    expect(createRow.querySelector(".bs-approval-kind")?.textContent).toBe("MCP server");
    expect(need(createRow, ".bs-approval-quote blockquote").textContent).toBe(createReq.reason);
    fireEvent.click(button(createRow, "Approve & Create"));
    await waitFor(() => expect(callsOf(sdk, "mcp_request_resolve")).toHaveLength(1));
    expect(callsOf(sdk, "mcp_request_resolve")[0]).toEqual({
      payload: {
        request_id: "mcpreq_create_1",
        approve: true,
        auth: null,
        user_note: null,
      },
    });

    const authRow = openRow(view.container, 1);
    fireEvent.click(button(authRow, "Authorize in Browser"));
    await waitFor(() => expect(callsOf(sdk, "mcp_request_start_oauth")).toHaveLength(1));
    expect(callsOf(sdk, "mcp_request_start_oauth")[0]).toEqual({ request_id: "mcpreq_auth_1" });
    await waitFor(() => expect(authRow.querySelector('[role="status"]')?.textContent).toContain("Opened your browser"));

    // Once the OAuth callback finishes and Core removes the waiting item, the card dismisses automatically.
    sdk.transport.onInvoke("mcp_requests_pending", () => []);
    announce(sdk, []);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-panel")).toBeNull());
  });

  it("renders Crewmate MCP update, set_enabled, delete, and revoke_auth cards and resolves them", async () => {
    const sdk = createTestSdk();
    const updateReq: McpRequestView = {
      request_id: "mcpreq_upd_1",
      kind: "update",
      session_id: "sess_crew",
      bot_id: "bot_crewmate",
      project_id: null,
      server_id: "mcp_1",
      server_name: "linear",
      scope: "project",
      payload: {
        proposed: {
          transport: { kind: "http", url: "https://mcp.linear.app/v2" },
          auth_kind: "oauth2",
          project_id: "proj_a",
        },
        changes: ["url: https://mcp.linear.app/mcp -> https://mcp.linear.app/v2"],
      },
      reason: "Upgrade Linear endpoint to v2.",
      status: "pending",
      user_note: null,
      created_at_ms: 1,
      resolved_at_ms: null,
    };
    const disableReq: McpRequestView = {
      request_id: "mcpreq_dis_1",
      kind: "set_enabled",
      session_id: "sess_crew",
      bot_id: "bot_crewmate",
      project_id: null,
      server_id: "mcp_1",
      server_name: "linear",
      scope: "project",
      payload: { enabled: false },
      reason: "Pause Linear during maintenance.",
      status: "pending",
      user_note: null,
      created_at_ms: 2,
      resolved_at_ms: null,
    };
    const deleteReq: McpRequestView = {
      request_id: "mcpreq_del_1",
      kind: "delete",
      session_id: "sess_crew",
      bot_id: "bot_crewmate",
      project_id: null,
      server_id: "mcp_2",
      server_name: "old-tool",
      scope: "global",
      payload: {
        transport: { kind: "stdio", command: "npx", args: ["-y", "old-mcp"] },
      },
      reason: "No longer used.",
      status: "pending",
      user_note: null,
      created_at_ms: 3,
      resolved_at_ms: null,
    };
    const revokeReq: McpRequestView = {
      request_id: "mcpreq_rev_1",
      kind: "revoke_auth",
      session_id: "sess_crew",
      bot_id: "bot_crewmate",
      project_id: null,
      server_id: "mcp_1",
      server_name: "linear",
      scope: "project",
      payload: { auth_kind: "bearer_token" },
      reason: "Rotate credentials.",
      status: "pending",
      user_note: null,
      created_at_ms: 4,
      resolved_at_ms: null,
    };

    sdk.transport.onInvoke("mcp_requests_pending", () => [updateReq, disableReq, deleteReq, revokeReq]);
    sdk.transport.onInvoke("mcp_request_resolve", (args) => {
      const payload = args?.payload;
      if (typeof payload !== "object" || payload === null || !("request_id" in payload)) {
        throw new Error("Missing MCP request id");
      }
      if (typeof payload.request_id !== "string") throw new Error("Invalid MCP request id");
      return {
        ...updateReq,
        request_id: payload.request_id,
        status: "approved",
      };
    });

    const view = renderWithSdk(<ApprovalPanel botId="bot_crewmate" />, sdk);
    announce(sdk, [
      waiting("mcp-request:mcpreq_upd_1", "mcp_request", "bot_crewmate", null),
      waiting("mcp-request:mcpreq_dis_1", "mcp_request", "bot_crewmate", null),
      waiting("mcp-request:mcpreq_del_1", "mcp_request", "bot_crewmate", null),
      waiting("mcp-request:mcpreq_rev_1", "mcp_request", "bot_crewmate", null),
    ]);
    await waitFor(() =>
      expect(view.container.querySelectorAll(".bs-approval-row")).toHaveLength(4),
    );

    const updRow = openRow(view.container, 0);
    expect(need(updRow, ".bs-approval-title").textContent).toBe('Update MCP server "linear" (project)');
    expect(updRow.textContent).toContain("url: https://mcp.linear.app/mcp -> https://mcp.linear.app/v2");
    fireEvent.click(button(updRow, "Approve & Update"));
    await waitFor(() => expect(callsOf(sdk, "mcp_request_resolve")).toHaveLength(1));

    const disRow = openRow(view.container, 1);
    expect(need(disRow, ".bs-approval-title").textContent).toBe('Disable MCP server "linear"');
    fireEvent.click(button(disRow, "Approve & Disable"));
    await waitFor(() => expect(callsOf(sdk, "mcp_request_resolve")).toHaveLength(2));

    const delRow = openRow(view.container, 2);
    expect(need(delRow, ".bs-approval-title").textContent).toBe('Delete MCP server "old-tool" (global)');
    expect(delRow.textContent).toContain("deletes any credentials stored for it");
    fireEvent.click(button(delRow, "Approve & Delete"));
    await waitFor(() => expect(callsOf(sdk, "mcp_request_resolve")).toHaveLength(3));

    const revRow = openRow(view.container, 3);
    expect(need(revRow, ".bs-approval-title").textContent).toBe('Revoke credentials for MCP server "linear"');
    fireEvent.click(button(revRow, "Approve & Revoke"));
    await waitFor(() => expect(callsOf(sdk, "mcp_request_resolve")).toHaveLength(4));
  });

  it("shows the items of the Packages view there", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("approval_list_pending", () => [
      packageItem({ req_id: "chg_core", bot_id: null }),
    ]);
    const view = renderWithSdk(<ApprovalPanel packages />, sdk);
    announce(sdk, [waiting("package:chg_core", "package", null, null)]);
    await waitFor(() => expect(view.container.querySelector(".bs-approval-row")).not.toBeNull());
    expect(view.container.querySelector(".bs-approval-title")?.textContent).toContain(
      "skin-classic-dashboard",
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

  it("marks the Bot on the left side that has something waiting", async () => {
    const sdk = createTestSdk();
    const view = renderWithSdk(
      <CrewSidebar topics={[]} place={{ kind: "overview" }} onOpen={() => {}} />,
      sdk,
    );
    expect(view.container.querySelector("[data-bot-id] .bs-approval-badge")).toBeNull();
    announce(sdk, [item("bot_reviewer", "proj_acme")]);
    await waitFor(() =>
      expect(
        need(view.container, '[data-bot-id="bot_reviewer"] .bs-approval-badge').textContent,
      ).toBe("1"),
    );
    expect(view.container.querySelector('[data-bot-id="bot_main"] .bs-approval-badge')).toBeNull();
  });
});
