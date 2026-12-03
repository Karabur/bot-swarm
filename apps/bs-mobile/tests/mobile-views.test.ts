// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { mountMobileApp } from "../src/main.js";
import { MockMobileRpcTransport, TauriMobileRpcTransport } from "../src/rpc.js";
import { MobileStore } from "../src/state.js";
import type { WorldSnapshot } from "../src/types.js";
import {
  createApprovalInboxDraft,
  renderApprovalInboxView,
} from "../src/views/approval-inbox-view.js";
import {
  createNodesViewDraft,
  renderNodesView,
} from "../src/views/nodes-view.js";
import {
  createPairingDraft,
  extractBsPairUri,
  parseBsPairUri,
  renderPairingView,
  scanForBsPairUri,
} from "../src/views/pairing-view.js";
import {
  createProjectChatDraft,
  renderProjectChatView,
} from "../src/views/project-chat-view.js";
import {
  createTasksMonitorDraft,
  renderTasksMonitorView,
} from "../src/views/tasks-monitor-view.js";

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function makeSeedSnapshot(): WorldSnapshot {
  return {
    generated_at_ms: 1_764_470_000_000,
    nodes: [
      {
        id: "node_desktop",
        name: "MacBook Pro",
        online: true,
        os: "macos",
        is_local: true,
        last_seen_ms: 1_764_470_000_000,
      },
      {
        id: "node_headless",
        name: "Prod Linux Box",
        online: false,
        os: "linux",
        is_local: false,
        last_seen_ms: 1_764_469_900_000,
      },
    ],
    projects: [
      {
        id: "proj_billing",
        name: "Acme Billing",
        node_id: "node_desktop",
        anchor_path: "/Users/dev/acme",
        pending_config_trust: false,
      },
      {
        id: "proj_ops",
        name: "Ops Daemon",
        node_id: "node_headless",
        anchor_path: "/srv/ops",
        pending_config_trust: false,
      },
    ],
    bots: [
      {
        id: "bot_main",
        node_id: "node_desktop",
        project_id: "proj_billing",
        name: "Main",
        role: "Coordinator",
        state: "idle",
        activity: "idle",
        paused: false,
      },
      {
        id: "bot_reviewer",
        node_id: "node_desktop",
        project_id: "proj_billing",
        name: "Code Reviewer",
        role: "Reviewer",
        state: "working",
        activity: "reading",
        paused: false,
      },
    ],
    sessions: [
      {
        id: "sess_task_active",
        kind: "task",
        node_id: "node_desktop",
        project_id: "proj_billing",
        bot_id: "bot_main",
        origin_session_id: "sess_chat_1",
        title: "Fix tax rounding",
        state: "acting",
        activity: "testing",
        worktree_branch: "bs/main/tax-rounding",
        progress: 0.65,
        complexity: 3,
        dag_steps: [
          {
            step_id: "plan",
            label: "Inspect tax engine",
            status: "completed",
            depends_on: [],
            iteration: 1,
          },
          {
            step_id: "test",
            label: "Run billing unit tests",
            status: "running",
            depends_on: ["plan"],
            iteration: 2,
          },
          {
            step_id: "summary",
            label: "Summarize diff",
            status: "pending",
            depends_on: ["test"],
            iteration: 1,
          },
        ],
        created_at_ms: 1_764_470_000_100,
        updated_at_ms: 1_764_470_000_500,
      },
      {
        id: "sess_task_done",
        kind: "task",
        node_id: "node_desktop",
        project_id: "proj_billing",
        bot_id: "bot_reviewer",
        origin_session_id: null,
        title: "Audit invoice schema",
        state: "completed",
        activity: "idle",
        worktree_branch: "bs/reviewer/invoice-audit",
        progress: 1.0,
        complexity: 2,
        dag_steps: [],
        created_at_ms: 1_764_469_800_000,
        updated_at_ms: 1_764_469_950_000,
      },
    ],
    subagents: [
      {
        id: "sub_1",
        session_id: "sess_task_active",
        parent_subagent_id: null,
        role: "test-runner",
        state: "acting",
        activity: "running_cli",
      },
      {
        id: "sub_2",
        session_id: "sess_task_active",
        parent_subagent_id: null,
        role: "diff-checker",
        state: "completed",
        activity: "idle",
      },
    ],
    recent_flows: [],
  };
}

describe("Mobile Remote Client Views (T9.1 - T9.3)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("T9.1: validates bspair:// URIs, rejects malformed schemes, and invokes pairNode", async () => {
    expect(parseBsPairUri("https://100.64.0.2:7443?fp=abc").ok).toBe(false);
    expect(parseBsPairUri("bspair://100.64.0.2").ok).toBe(false);
    expect(parseBsPairUri("bspair://100.64.0.2:7443").ok).toBe(false);

    const valid = parseBsPairUri(
      "bspair://100.64.0.2:7443?fp=deadbeefcafe&secret=supersecrettoken&exp=1999999999999",
    );
    expect(valid.ok).toBe(true);
    if (valid.ok) {
      expect(valid.value.host).toBe("100.64.0.2");
      expect(valid.value.port).toBe(7443);
      expect(valid.value.fingerprint).toBe("deadbeefcafe");
    }

    const rpc = new MockMobileRpcTransport({ snapshot: makeSeedSnapshot() });
    const pairSpy = vi.spyOn(rpc, "pairNode");
    const store = new MobileStore(rpc);
    await store.bootstrap();

    const container = document.createElement("div");
    document.body.appendChild(container);
    const draft = createPairingDraft();
    renderPairingView(container, store, draft);

    const input = container.querySelector<HTMLInputElement>(
      '[data-role="pair-uri-input"]',
    )!;
    const submitBtn = container.querySelector<HTMLButtonElement>(
      '[data-action="submit-pair"]',
    )!;
    expect(submitBtn.disabled).toBe(true);
    // The hint names the command as it must be typed: `pair` needs `--role`.
    expect(container.textContent).toContain("bot-swarm-daemon pair --role admin-client");

    // Invalid scheme shows error and keeps submit disabled
    input.value = "http://bad-scheme:7443?fp=123";
    input.dispatchEvent(new Event("input"));
    expect(
      container.querySelector('[data-role="pair-validation-error"]')?.textContent,
    ).toContain("bspair://");
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="submit-pair"]')
        ?.disabled,
    ).toBe(true);

    // Without BarcodeDetector (WKWebView), no scan button; the paste path is offered instead.
    expect(container.querySelector('[data-action="scan-qr"]')).toBeNull();
    expect(
      container.querySelector('[data-role="pair-paste-hint"]')?.textContent,
    ).toContain("paste");

    // Valid URI enables submit and calls pairNode
    const validUri =
      "bspair://100.64.0.8:7443?fp=0123456789abcdef&secret=tok_123456789";
    const nextInput = container.querySelector<HTMLInputElement>(
      '[data-role="pair-uri-input"]',
    )!;
    nextInput.value = validUri;
    nextInput.dispatchEvent(new Event("input"));

    expect(
      container.querySelector('[data-role="pair-preview"]')?.textContent,
    ).toContain("100.64.0.8:7443");

    container
      .querySelector<HTMLFormElement>('[data-form="pair-node"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(pairSpy).toHaveBeenCalledWith(validUri);
    expect(
      store.getState().snapshot.nodes.some((n) => n.name === "100.64.0.8"),
    ).toBe(true);
  });

  it("T9.1: pairing works without BarcodeDetector via paste, and scans with it when present", async () => {
    const uri =
      "bspair://192.168.1.25:9443?fp=3f2a9c0d&secret=AbCdEfGh_-12&exp=1999999999999";
    expect(extractBsPairUri(`URI: ${uri}\nFP : 3f2a9c0d`)).toBe(uri);
    expect(extractBsPairUri(`(${uri}).`)).toBe(uri);
    expect(extractBsPairUri("no ticket here")).toBeNull();

    const rpc = new MockMobileRpcTransport({ snapshot: makeSeedSnapshot() });
    const store = new MobileStore(rpc);
    await store.bootstrap();

    // Pasting the whole terminal banner line keeps only the URI.
    const container = document.createElement("div");
    document.body.appendChild(container);
    const draft = createPairingDraft();
    renderPairingView(container, store, draft, {});
    const input = container.querySelector<HTMLInputElement>('[data-role="pair-uri-input"]')!;
    input.value = `URI: ${uri}`;
    input.dispatchEvent(new Event("input"));
    expect(draft.uriInput).toBe(uri);
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="submit-pair"]')?.disabled,
    ).toBe(false);

    // The Paste button reads the clipboard when the WebView allows it.
    const readText = vi.fn().mockResolvedValue(`Expected peer role: admin-client\nURI: ${uri}`);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { readText },
    });
    const pasteDraft = createPairingDraft();
    const pasteContainer = document.createElement("div");
    renderPairingView(pasteContainer, store, pasteDraft, {});
    pasteContainer.querySelector<HTMLButtonElement>('[data-action="paste-uri"]')!.click();
    await flushMicrotasks();
    expect(readText).toHaveBeenCalled();
    expect(pasteDraft.uriInput).toBe(uri);

    // With BarcodeDetector, frames are scanned until a bspair:// code shows up, and the
    // camera is released.
    const stop = vi.fn();
    let calls = 0;
    class FakeDetector {
      constructor(_opts: { formats: string[] }) {}
      async detect(): Promise<Array<{ rawValue?: string }>> {
        calls += 1;
        if (calls < 3) {
          return calls === 2 ? [{ rawValue: "https://example.com" }] : [];
        }
        return [{ rawValue: uri }];
      }
    }
    const deps = {
      BarcodeDetector: FakeDetector,
      getUserMedia: async () => {
        const stream = new MediaStream();
        stream.getTracks = () => [{ stop }] as unknown as MediaStreamTrack[];
        return stream;
      },
    };
    await expect(scanForBsPairUri(deps, { intervalMs: 1, timeoutMs: 1_000 })).resolves.toBe(uri);
    expect(calls).toBe(3);
    expect(stop).toHaveBeenCalledTimes(1);

    const scanDraft = createPairingDraft();
    const scanContainer = document.createElement("div");
    calls = 2;
    renderPairingView(scanContainer, store, scanDraft, deps);
    expect(scanContainer.querySelector('[data-role="pair-paste-hint"]')).toBeNull();
    scanContainer.querySelector<HTMLButtonElement>('[data-action="scan-qr"]')!.click();
    for (let i = 0; i < 20 && scanDraft.uriInput !== uri; i++) {
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(scanDraft.uriInput).toBe(uri);
    expect(scanDraft.qrMessage).toContain("Detected");

    Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
  });

  it("T9.2: nodes-view shows online/offline, locked vault unseal over mTLS, and Pause All Bots", async () => {
    const rpc = new MockMobileRpcTransport({
      snapshot: makeSeedSnapshot(),
      nodeStatuses: [
        {
          node_id: "node_desktop",
          vault_state: "unlocked",
          active_session_count: 2,
          paused: false,
          pending_approval_count: 0,
        },
        {
          node_id: "node_headless",
          vault_state: "locked",
          active_session_count: 0,
          paused: false,
          pending_approval_count: 1,
        },
      ],
    });
    const unsealSpy = vi.spyOn(rpc, "unsealVault");
    const pauseSpy = vi.spyOn(rpc, "setNodePaused");

    const store = new MobileStore(rpc);
    await store.bootstrap();

    const container = document.createElement("div");
    document.body.appendChild(container);
    const draft = createNodesViewDraft();
    const render = () => renderNodesView(container, store, draft);
    store.subscribe(render);
    render();

    expect(
      container.querySelector(
        '[data-node-card="node_desktop"] [data-node-status="online"]',
      )?.textContent?.trim(),
    ).toBe("online");
    expect(
      container.querySelector(
        '[data-node-card="node_headless"] [data-node-status="offline"]',
      )?.textContent?.trim(),
    ).toBe("offline");
    expect(
      container.querySelector(
        '[data-role="unlock-vault-panel"][data-node-id="node_headless"]',
      ),
    ).not.toBeNull();

    // Enter passphrase and unseal locked headless node
    const passInput = container.querySelector<HTMLInputElement>(
      '[data-role="vault-passphrase"][data-node-id="node_headless"]',
    )!;
    passInput.value = "correct-horse-battery";
    passInput.dispatchEvent(new Event("input"));

    container
      .querySelector<HTMLFormElement>(
        '[data-form="unseal-vault"][data-node-id="node_headless"]',
      )!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(unsealSpy).toHaveBeenCalledWith(
      "node_headless",
      "correct-horse-battery",
    );
    expect(
      container.querySelector(
        '[data-role="unlock-vault-panel"][data-node-id="node_headless"]',
      ),
    ).toBeNull();
    expect(
      container
        .querySelector('[data-node-card="node_headless"] [data-vault-state]')
        ?.getAttribute("data-vault-state"),
    ).toBe("unlocked");

    // Pause All Bots on desktop node asks first, then pauses on confirm
    container
      .querySelector<HTMLButtonElement>(
        '[data-action="toggle-pause"][data-node-id="node_desktop"]',
      )!
      .click();
    await flushMicrotasks();
    expect(pauseSpy).not.toHaveBeenCalled();
    container
      .querySelector<HTMLButtonElement>(
        '[data-action="confirm-pause"][data-node-id="node_desktop"]',
      )!
      .click();
    await flushMicrotasks();

    expect(pauseSpy).toHaveBeenCalledWith("node_desktop", true);
    expect(container.querySelector('[data-role="confirm-pause"]')).toBeNull();
    expect(
      store.getState().snapshot.bots.every((b) => b.paused === true),
    ).toBe(true);
  });

  it("T9.2: approval-inbox-view renders unified diff, PermissionDelta pills, XSS-escaped payload, and submits signed approval/rejection", async () => {
    const rpc = new MockMobileRpcTransport({
      snapshot: makeSeedSnapshot(),
      approvals: [
        {
          node_id: "node_desktop",
          change_requests: [
            {
              req_id: "chg_01",
              target_package_id: "plugin.billing-sync",
              rationale: 'Add outbound invoice webhook <script>alert("xss")</script>',
              diff_text:
                "@@ -1,2 +1,3 @@\n-old_line\n+new_line <img src=x onerror=alert(1)>\n unchanged",
              permission_delta: {
                added_exec: [],
                removed_exec: [],
                added_net: ["https://api.stripe.com"],
                removed_net: [],
                added_fs: ["read:/etc/hosts"],
                removed_fs: [],
                added_agents: ["bot:bot_main"],
                removed_agents: ["project:proj_old"],
                added_secrets: ["stripe_prod"],
                removed_secrets: ["linear"],
              },
              payload_sha256: "abcdef1234567890abcdef",
              created_at_ms: 1_764_470_001_000,
            },
            {
              req_id: "chg_02",
              target_package_id: "skin.experimental",
              rationale: "Minor CSS tweak",
              diff_text: "-a\n+b",
              permission_delta: {
                added_exec: ["sh"],
                removed_exec: [],
                added_net: [],
                removed_net: [],
                added_fs: [],
                removed_fs: [],
              },
              payload_sha256: "9999888877776666",
              created_at_ms: 1_764_470_002_000,
            },
          ],
          untrusted_configs: [
            {
              config_path: "/Users/dev/acme/bot.toml",
              sha256_hex: "deadbeef00112233",
              kind: "bot.toml",
            },
          ],
          askpass_prompts: [
            {
              prompt_id: "ask_1",
              command_summary: "sudo apt-get update",
              created_at_ms: 1_764_470_003_000,
            },
          ],
        },
      ],
    });
    const submitSpy = vi.spyOn(rpc, "submitSignedApproval");
    const store = new MobileStore(rpc);
    await store.bootstrap();

    const container = document.createElement("div");
    document.body.appendChild(container);
    const draft = createApprovalInboxDraft();
    const render = () => renderApprovalInboxView(container, store, draft);
    store.subscribe(render);
    render();

    // Ensure no raw script or img tags were injected (XSS prevention)
    expect(container.querySelectorAll("script").length).toBe(0);
    expect(container.querySelectorAll("img").length).toBe(0);

    // Check diff coloring & permission delta pills
    const req1 = container.querySelector('[data-approval-req="chg_01"]')!;
    expect(req1.querySelectorAll(".diff-add").length).toBe(1);
    expect(req1.querySelectorAll(".diff-del").length).toBe(1);
    expect(req1.querySelectorAll(".diff-hunk").length).toBe(1);
    expect(req1.textContent).toContain("+net: https://api.stripe.com");
    expect(req1.textContent).toContain("+fs: read:/etc/hosts");
    // Logic plugin fields: who may call its tools, and the Bot secrets it may lease.
    expect(req1.textContent).toContain("+agent tools for: bot:bot_main");
    expect(req1.textContent).toContain("-agent tools for: project:proj_old");
    const secretPill = req1.querySelector('[data-permission-pill="+secret"]');
    expect(secretPill?.textContent).toBe("+secret: stripe_prod");
    expect(secretPill?.classList.contains("pill-danger")).toBe(true);
    const removedSecret = req1.querySelector('[data-permission-pill="-secret"]');
    expect(removedSecret?.textContent).toBe("-secret: linear");
    expect(removedSecret?.classList.contains("pill-danger")).toBe(false);
    // An older node sends no such fields: chg_02 still renders its pills.
    const req2 = container.querySelector('[data-approval-req="chg_02"]')!;
    expect(req2.textContent).toContain("+exec: sh");
    expect(req2.querySelector('[data-permission-pill="+secret"]')).toBeNull();

    // Check untrusted config & askpass cards
    expect(
      container.querySelector('[data-untrusted-config="/Users/dev/acme/bot.toml"]')
        ?.textContent,
    ).toContain("deadbeef00112233");
    expect(
      container.querySelector('[data-askpass-prompt="ask_1"]')?.textContent,
    ).toContain("sudo apt-get update");

    // Approvals are signed by the device key but not biometric-gated: the label says so.
    const approveLabel = req1
      .querySelector('[data-action="approve-change"]')
      ?.textContent?.trim();
    expect(approveLabel).toBe("Approve & Sign");
    expect(container.textContent).not.toMatch(/FaceID|Biometric/i);

    // Add note and Approve chg_01
    const noteInput = req1.querySelector<HTMLInputElement>(
      '[data-approval-note="chg_01"]',
    )!;
    noteInput.value = "Verified Stripe endpoint";
    noteInput.dispatchEvent(new Event("input"));

    req1
      .querySelector<HTMLButtonElement>('[data-action="approve-change"]')!
      .click();
    await flushMicrotasks();

    expect(submitSpy).toHaveBeenCalledWith({
      nodeId: "node_desktop",
      reqId: "chg_01",
      payloadSha256: "abcdef1234567890abcdef",
      approved: true,
      note: "Verified Stripe endpoint",
    });
    expect(container.querySelector('[data-approval-req="chg_01"]')).toBeNull();

    // Reject chg_02
    container
      .querySelector<HTMLButtonElement>(
        '[data-approval-req="chg_02"] [data-action="reject-change"]',
      )!
      .click();
    await flushMicrotasks();

    expect(submitSpy).toHaveBeenCalledWith({
      nodeId: "node_desktop",
      reqId: "chg_02",
      payloadSha256: "9999888877776666",
      approved: false,
      note: null,
    });
    expect(container.querySelector('[data-approval-req="chg_02"]')).toBeNull();
  });

  it("T9.3: WorldDelta updates MobileStore, project-chat inserts @bot mentions & spins off task, and tasks-monitor controls sessions", async () => {
    const rpc = new MockMobileRpcTransport({
      snapshot: makeSeedSnapshot(),
      messages: {
        "node_desktop::proj_billing::proj:proj_billing:workspace": [
          {
            msg_id: "msg_seed_1",
            channel_id: "proj:proj_billing:workspace",
            project_id: "proj_billing",
            hlc: { wall_ms: 1_764_470_000_000, logical: 1, node_id: "node_desktop" },
            origin_node_id: "node_desktop",
            sender_kind: "bot",
            sender_id: "bot_main",
            body: "Found **rounding bug** in `tax.rs`. <script>bad()</script>",
            mentions: [],
            reply_to_msg_id: null,
            created_at_ms: 1_764_470_000_000,
          },
        ],
      },
    });
    const sendSpy = vi.spyOn(rpc, "sendChatMessage");
    const spinSpy = vi.spyOn(rpc, "spinOffTask");
    const controlSpy = vi.spyOn(rpc, "controlSession");

    const store = new MobileStore(rpc);
    await store.bootstrap();

    const root = document.createElement("div");
    document.body.appendChild(root);
    const unmount = mountMobileApp(root, store, { worldRenderDelayMs: 0 });

    // Chat tab is active by default
    expect(root.querySelectorAll("script").length).toBe(0);
    expect(root.querySelector('[data-message-id="msg_seed_1"]')?.innerHTML).toContain(
      "<strong>rounding bug</strong>",
    );

    // Tap @code-reviewer pill to insert mention
    root
      .querySelector<HTMLButtonElement>(
        '[data-action="insert-mention"][data-bot-slug="code-reviewer"]',
      )!
      .click();
    const chatInput = root.querySelector<HTMLTextAreaElement>(
      '[data-role="chat-input"]',
    )!;
    expect(chatInput.value).toBe("@code-reviewer ");

    chatInput.value = "@code-reviewer Please inspect invoice totals";
    chatInput.dispatchEvent(new Event("input"));
    root
      .querySelector<HTMLFormElement>('[data-form="chat-composer"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(sendSpy).toHaveBeenCalledWith({
      nodeId: "node_desktop",
      channelId: "proj:proj_billing:workspace",
      projectId: "proj_billing",
      botId: null,
      body: "@code-reviewer Please inspect invoice totals",
      mentions: ["code-reviewer"],
    });

    // Spin off msg_seed_1 as parallel task
    root
      .querySelector<HTMLButtonElement>(
        '[data-message-id="msg_seed_1"] [data-action="spin-off-msg"]',
      )!
      .click();
    root
      .querySelector<HTMLFormElement>('[data-form="spin-off-task"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(spinSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeId: "node_desktop",
        projectId: "proj_billing",
        botId: "bot_main",
        useWorktree: true,
      }),
    );

    // Automatically switched to Tasks tab
    expect(store.getState().activeTab).toBe("tasks");

    // Verify nested subagent count & dag_steps checklist on sess_task_active
    const activeCard = root.querySelector('[data-session-id="sess_task_active"]')!;
    expect(
      activeCard.querySelector('[data-role="subagent-count"]')?.textContent,
    ).toContain("2 subagents (test-runner)");
    expect(
      activeCard.querySelector('[data-dag-step="test"]')?.getAttribute(
        "data-step-status",
      ),
    ).toBe("running");
    expect(activeCard.querySelector('[data-dag-step="test"]')?.textContent).toContain(
      "×2",
    );

    // Stream incremental WorldDelta updating step and adding a subagent
    rpc.emitWorldDelta({
      type: "entity_upserted",
      entity: {
        entity_kind: "subagent",
        id: "sub_3",
        session_id: "sess_task_active",
        parent_subagent_id: null,
        role: "verifier",
        state: "thinking",
        activity: "thinking",
      },
    });
    // World changes repaint in one batch shortly after (review-3 U15).
    await flushMicrotasks();
    expect(
      root.querySelector(
        '[data-session-id="sess_task_active"] [data-role="subagent-count"]',
      )?.textContent,
    ).toContain("3 subagents");

    // Live Steer active session
    const steerInput = root.querySelector<HTMLInputElement>(
      '[data-steer-input="sess_task_active"]',
    )!;
    steerInput.value = "Focus on VAT edge cases";
    steerInput.dispatchEvent(new Event("input"));
    root
      .querySelector<HTMLFormElement>(
        '[data-form="steer-session"][data-session-id="sess_task_active"]',
      )!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flushMicrotasks();

    expect(controlSpy).toHaveBeenCalledWith("node_desktop", "sess_task_active", {
      kind: "steer",
      message: "Focus on VAT edge cases",
    });

    // Cancel active session
    root
      .querySelector<HTMLButtonElement>(
        '[data-action="cancel-session"][data-session-id="sess_task_active"]',
      )!
      .click();
    await flushMicrotasks();
    expect(controlSpy).toHaveBeenCalledWith("node_desktop", "sess_task_active", {
      kind: "cancel",
    });

    // 1-Click Merge Branch on completed worktree task
    root
      .querySelector<HTMLButtonElement>(
        '[data-action="merge-worktree"][data-session-id="sess_task_done"]',
      )!
      .click();
    await flushMicrotasks();
    expect(controlSpy).toHaveBeenCalledWith("node_desktop", "sess_task_done", {
      kind: "merge_worktree",
    });

    // Standalone view sanity check for chat channel switch (1:1 bot chat)
    await store.selectChannel("bot_reviewer");
    const chatContainer = document.createElement("div");
    renderProjectChatView(chatContainer, store, createProjectChatDraft());
    expect(
      chatContainer
        .querySelector('[data-action="select-channel"][data-channel-id="bot_reviewer"]')
        ?.classList.contains("active"),
    ).toBe(true);

    // Standalone tasks-monitor render check
    const tasksContainer = document.createElement("div");
    renderTasksMonitorView(tasksContainer, store, createTasksMonitorDraft());
    expect(tasksContainer.querySelectorAll("[data-session-id]").length).toBeGreaterThanOrEqual(2);

    unmount();
    await store.destroy();
  });

  it("TauriMobileRpcTransport forwards commands and bs://world-delta events to window.__TAURI__", async () => {
    const invoke = vi.fn().mockResolvedValue({ ok: true });
    const listen = vi.fn().mockResolvedValue(() => undefined);
    (window as unknown as { __TAURI__?: unknown }).__TAURI__ = {
      core: { invoke },
      event: { listen },
    };

    const transport = new TauriMobileRpcTransport();
    await transport.getWorldSnapshot();
    await transport.pairNode("bspair://host:7443?fp=abc&secret=xyz");
    await transport.listNodesStatus();
    await transport.setNodePaused("node_1", true);
    await transport.unsealVault("node_1", "pw");
    await transport.listPendingApprovals();
    await transport.submitSignedApproval({
      nodeId: "node_1",
      reqId: "chg_1",
      payloadSha256: "sha",
      approved: true,
      note: "ok",
    });
    await transport.syncChatMessages("node_1", "proj:proj_1:workspace", "proj_1");
    await transport.sendChatMessage({
      nodeId: "node_1",
      channelId: "proj:proj_1:workspace",
      projectId: "proj_1",
      botId: null,
      body: "hi",
      mentions: [],
    });
    await transport.spinOffTask({
      nodeId: "node_1",
      projectId: "proj_1",
      botId: "bot_1",
      originSessionId: null,
      title: "T",
      prompt: "P",
      useWorktree: true,
    });
    await transport.controlSession("node_1", "sess_1", { kind: "cancel" });
    await transport.listCatalogs("node_1", "proj_1");
    await transport.launchCatalogItem({
      nodeId: "node_1",
      catalogId: "workflows",
      itemId: "wf_1",
      projectId: "proj_1",
      botId: "bot_1",
      params: { goal: "ship" },
    });
    await transport.searchProjectContext("node_1", "proj_1", "tax", 10);
    const unsub = await transport.subscribeWorldDeltas(() => undefined);
    unsub();
    const unsubBoth = await transport.subscribeWorldDeltas(
      () => undefined,
      () => undefined,
    );
    unsubBoth();

    expect(invoke).toHaveBeenCalledWith("mobile_get_world_snapshot", undefined);
    expect(invoke).toHaveBeenCalledWith("mobile_pair_node", {
      uri: "bspair://host:7443?fp=abc&secret=xyz",
    });
    expect(invoke).toHaveBeenCalledWith("mobile_list_catalogs", {
      nodeId: "node_1",
      projectId: "proj_1",
    });
    expect(invoke).toHaveBeenCalledWith("mobile_search_project_context", {
      nodeId: "node_1",
      projectId: "proj_1",
      query: "tax",
      limit: 10,
    });
    expect(listen).toHaveBeenCalledWith(
      "bs://world-delta",
      expect.any(Function),
    );
    expect(listen).toHaveBeenCalledWith(
      "bs://world-resync",
      expect.any(Function),
    );

    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  });
});
