// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { MockMobileRpcTransport } from "../src/rpc.js";
import { MobileStore } from "../src/state.js";
import type { WorldSnapshot } from "../src/types.js";
import {
  createApprovalInboxDraft,
  renderApprovalInboxView,
} from "../src/views/approval-inbox-view.js";
import { createNodesViewDraft, renderNodesView } from "../src/views/nodes-view.js";
import {
  createProjectChatDraft,
  renderProjectChatView,
} from "../src/views/project-chat-view.js";
import {
  createTasksMonitorDraft,
  renderTasksMonitorView,
} from "../src/views/tasks-monitor-view.js";

function flush(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

/** A promise the test resolves or rejects by hand, to look at the UI while a call is pending. */
function deferred<T>(): {
  promise: Promise<T>;
  resolve: (v: T) => void;
  reject: (e: unknown) => void;
} {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function seed(): WorldSnapshot {
  return {
    generated_at_ms: 1,
    nodes: [
      { id: "node_a", name: "Node A", online: true, os: "macos", is_local: true, last_seen_ms: 1 },
    ],
    projects: [
      { id: "proj_a", name: "Project A", node_id: "node_a", anchor_path: "/a", pending_config_trust: false },
    ],
    bots: [
      {
        id: "bot_main",
        node_id: "node_a",
        project_id: "proj_a",
        name: "Main",
        role: "Coordinator",
        state: "idle",
        activity: "idle",
        paused: false,
      },
    ],
    sessions: [
      {
        id: "sess_1",
        kind: "task",
        node_id: "node_a",
        project_id: "proj_a",
        bot_id: "bot_main",
        origin_session_id: null,
        title: "Task one",
        state: "acting",
        activity: "testing",
        worktree_branch: null,
        progress: 0.5,
        complexity: null,
        dag_steps: [],
        created_at_ms: 1,
        updated_at_ms: 2,
      },
    ],
    subagents: [],
    recent_flows: [],
  };
}

async function setup(extra: ConstructorParameters<typeof MockMobileRpcTransport>[0] = {}) {
  const rpc = new MockMobileRpcTransport({ snapshot: seed(), ...extra });
  const store = new MobileStore(rpc);
  await store.bootstrap();
  const container = document.createElement("div");
  document.body.appendChild(container);
  return { rpc, store, container };
}

describe("mobile actions keep input and report failures (review-3 U14)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("a failed chat send keeps the draft, shows the error, and a retry sends it", async () => {
    const { rpc, store, container } = await setup();
    const pending = deferred<{ msg_id: string; hlc: string }>();
    const sendSpy = vi.spyOn(rpc, "sendChatMessage").mockReturnValueOnce(pending.promise);
    const draft = createProjectChatDraft();
    store.subscribe(() => renderProjectChatView(container, store, draft));
    renderProjectChatView(container, store, draft);

    const input = container.querySelector<HTMLTextAreaElement>('[data-role="chat-input"]')!;
    input.value = "hello bots";
    input.dispatchEvent(new Event("input"));
    container
      .querySelector('[data-form="chat-composer"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));

    // While pending: Send is disabled and a second submit sends nothing.
    const sendBtn = () => container.querySelector<HTMLButtonElement>('[data-action="send-chat"]')!;
    expect(sendBtn().disabled).toBe(true);
    container
      .querySelector('[data-form="chat-composer"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    expect(sendSpy).toHaveBeenCalledTimes(1);

    pending.reject(new Error("network down"));
    await flush();

    expect(draft.composerText).toBe("hello bots");
    expect(
      container.querySelector<HTMLTextAreaElement>('[data-role="chat-input"]')!.value,
    ).toBe("hello bots");
    expect(container.querySelector('[data-role="send-error"]')?.textContent).toContain(
      "network down",
    );
    expect(sendBtn().disabled).toBe(false);

    // Retry goes through the real mock and clears the draft.
    container
      .querySelector('[data-form="chat-composer"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(sendSpy).toHaveBeenCalledTimes(2);
    expect(draft.composerText).toBe("");
    expect(container.querySelector('[data-role="send-error"]')).toBeNull();
  });

  it("the spin-off form stays open with its inputs until the task is created", async () => {
    const { rpc, store, container } = await setup({
      messages: {
        "node_a::proj_a::proj:proj_a:workspace": [
          {
            msg_id: "m1",
            channel_id: "proj:proj_a:workspace",
            project_id: "proj_a",
            hlc: { wall_ms: 1, logical: 1, node_id: "node_a" },
            origin_node_id: "node_a",
            sender_kind: "bot",
            sender_id: "bot_main",
            body: "Investigate the flaky test",
            mentions: [],
            reply_to_msg_id: null,
            created_at_ms: 1,
          },
        ],
      },
    });
    await store.syncActiveChat();
    vi.spyOn(rpc, "spinOffTask").mockRejectedValueOnce(new Error("node offline"));
    const draft = createProjectChatDraft();
    renderProjectChatView(container, store, draft);

    container.querySelector<HTMLButtonElement>('[data-action="spin-off-msg"]')?.click();
    const form = container.querySelector('[data-form="spin-off-task"]');
    expect(form).not.toBeNull();
    form!.dispatchEvent(new Event("submit", { cancelable: true }));
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="confirm-spin-off"]')!.disabled,
    ).toBe(true);
    await flush();

    expect(container.querySelector('[data-form="spin-off-task"]')).not.toBeNull();
    expect(container.querySelector('[data-role="spinoff-error"]')?.textContent).toContain(
      "node offline",
    );
    expect(draft.spinOffPrompt).toBe("Investigate the flaky test");
    expect(store.getState().activeTab).toBe("chat");
  });

  it("task actions disable their buttons while pending and show a refusal on the card", async () => {
    const { rpc, store, container } = await setup();
    const pending = deferred<{ session_id: string; ok: boolean; detail?: string | null }>();
    const controlSpy = vi.spyOn(rpc, "controlSession").mockReturnValueOnce(pending.promise);
    const draft = createTasksMonitorDraft();
    renderTasksMonitorView(container, store, draft);

    const steer = container.querySelector<HTMLInputElement>('[data-steer-input="sess_1"]')!;
    steer.value = "focus on VAT";
    steer.dispatchEvent(new Event("input"));
    container
      .querySelector('[data-form="steer-session"]')!
      .dispatchEvent(new Event("submit", { cancelable: true }));

    const cancelBtn = container.querySelector<HTMLButtonElement>('[data-action="cancel-session"]')!;
    expect(cancelBtn.disabled).toBe(true);
    cancelBtn.click();
    expect(controlSpy).toHaveBeenCalledTimes(1);

    pending.resolve({ session_id: "sess_1", ok: false, detail: "session is busy" });
    await flush();

    expect(container.querySelector('[data-role="session-action-error"]')?.textContent).toContain(
      "session is busy",
    );
    expect(
      container.querySelector<HTMLInputElement>('[data-steer-input="sess_1"]')!.value,
    ).toBe("focus on VAT");
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="cancel-session"]')!.disabled,
    ).toBe(false);
  });

  it("an approval decision that fails keeps the card and its note", async () => {
    const { rpc, store, container } = await setup({
      approvals: [
        {
          node_id: "node_a",
          change_requests: [
            {
              req_id: "chg_1",
              target_package_id: "plugin.x",
              rationale: "why",
              diff_text: "+a",
              permission_delta: {
                added_exec: [],
                removed_exec: [],
                added_net: [],
                removed_net: [],
                added_fs: [],
                removed_fs: [],
              },
              payload_sha256: "abc",
              created_at_ms: 1,
            },
          ],
          untrusted_configs: [],
          askpass_prompts: [],
        },
      ],
    });
    const pending = deferred<{ req_id: string; accepted: boolean; error?: string | null }>();
    const submitSpy = vi.spyOn(rpc, "submitSignedApproval").mockReturnValueOnce(pending.promise);
    const draft = createApprovalInboxDraft();
    store.subscribe(() => renderApprovalInboxView(container, store, draft));
    renderApprovalInboxView(container, store, draft);

    const note = container.querySelector<HTMLInputElement>('[data-approval-note="chg_1"]')!;
    note.value = "looks fine";
    note.dispatchEvent(new Event("input"));
    container.querySelector<HTMLButtonElement>('[data-action="approve-change"]')!.click();

    expect(
      container.querySelector<HTMLButtonElement>('[data-action="approve-change"]')!.disabled,
    ).toBe(true);
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="reject-change"]')!.disabled,
    ).toBe(true);
    container.querySelector<HTMLButtonElement>('[data-action="reject-change"]')!.click();
    expect(submitSpy).toHaveBeenCalledTimes(1);

    pending.resolve({ req_id: "chg_1", accepted: false, error: "stale payload hash" });
    await flush();

    expect(container.querySelector('[data-approval-req="chg_1"]')).not.toBeNull();
    expect(container.querySelector('[data-role="approval-error"]')?.textContent).toContain(
      "stale payload hash",
    );
    expect(
      container.querySelector<HTMLInputElement>('[data-approval-note="chg_1"]')!.value,
    ).toBe("looks fine");
  });

  it("Pause All Bots asks first, can be kept running, and shows a failure", async () => {
    const { rpc, store, container } = await setup({
      nodeStatuses: [
        {
          node_id: "node_a",
          vault_state: "unlocked",
          active_session_count: 1,
          paused: false,
          pending_approval_count: 0,
        },
      ],
    });
    const pauseSpy = vi.spyOn(rpc, "setNodePaused").mockRejectedValueOnce(new Error("timeout"));
    const draft = createNodesViewDraft();
    renderNodesView(container, store, draft);

    container.querySelector<HTMLButtonElement>('[data-action="toggle-pause"]')!.click();
    expect(container.querySelector('[data-role="confirm-pause"]')).not.toBeNull();
    container.querySelector<HTMLButtonElement>('[data-action="cancel-pause"]')!.click();
    expect(container.querySelector('[data-role="confirm-pause"]')).toBeNull();
    expect(pauseSpy).not.toHaveBeenCalled();

    container.querySelector<HTMLButtonElement>('[data-action="toggle-pause"]')!.click();
    container.querySelector<HTMLButtonElement>('[data-action="confirm-pause"]')!.click();
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="confirm-pause"]')!.disabled,
    ).toBe(true);
    await flush();

    expect(pauseSpy).toHaveBeenCalledWith("node_a", true);
    expect(container.querySelector('[data-role="pause-error"]')?.textContent).toContain("timeout");
    expect(store.getState().snapshot.bots.every((b) => !b.paused)).toBe(true);
  });
});
