import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  BsActiveSessionsRail,
  BsBotRoster,
  BsBotWorkspaceEditor,
  BsCatalogLauncher,
  BsChatPane,
  BsContextMountsManager,
  BsDrawerHost,
  BsNodeProjectSwitcher,
  BsPackageManager,
  BsPluginSettingsForm,
  BsSessionInspector,
  BsWorkflowDagView,
  DrawerController,
  SkinSdkClient,
  WorldStore,
  registerAllSkinSdkElements,
  renderSafeMarkdown,
  setSkinIpcTransport,
} from "../src/index.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

describe("@bot-swarm/skin-sdk custom elements", () => {
  let transport: MockIpcTransport;
  let client: SkinSdkClient;
  let store: WorldStore;

  beforeEach(() => {
    document.body.innerHTML = "";
    registerAllSkinSdkElements();
    transport = new MockIpcTransport();
    setSkinIpcTransport(transport);
    client = new SkinSdkClient(transport);
    store = new WorldStore(client);
    store.loadSnapshot(createSampleSnapshot());
  });

  it("renders <bs-chat-pane> safely against XSS, supports @bot autocomplete, send, and spin off task", async () => {
    transport.onInvoke("chat_send_message", (args) => ({
      session_id: "sess_chat_1",
      message: {
        msg_id: "m_user",
        sender_kind: "user",
        sender_id: "user",
        body: String(args?.body ?? ""),
        created_at_ms: 100,
      },
      reply: {
        msg_id: "m_bot",
        sender_kind: "bot",
        sender_id: "bot_main",
        sender_name: "Main",
        body: 'Here is a fix:\n```ts\nconst x = 1;\n```\n<script>window.__xss=1</script> [bad](javascript:alert(1))',
        created_at_ms: 101,
      },
    }));
    transport.onInvoke("session_spawn_task", () => ({ session_id: "sess_spawned_1" }));

    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "dm";
    chat.botId = "bot_main";
    chat.projectId = "proj_acme";
    document.body.appendChild(chat);

    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    expect(input).toBeTruthy();
    if (!input) return;

    // Trigger @bot autocomplete
    input.value = "Hey @rev";
    input.dispatchEvent(new Event("input"));
    const acBtn = chat.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-mention-bot="bot_reviewer"]',
    );
    expect(acBtn).toBeTruthy();
    acBtn?.click();

    const updatedInput = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    expect(updatedInput?.value).toBe("Hey @reviewer ");

    // Send message
    const sendBtn = chat.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-action="send-chat"]',
    );
    sendBtn?.click();

    await vi.waitFor(() => {
      expect(
        chat.shadowRoot?.querySelectorAll(".bs-msg").length,
      ).toBeGreaterThanOrEqual(2);
    });

    // XSS verification: no <script> tag or javascript: <a> injected
    expect(chat.shadowRoot?.querySelector("script")).toBeNull();
    expect(chat.shadowRoot?.querySelector('a[href^="javascript:"]')).toBeNull();
    expect(chat.shadowRoot?.textContent).toContain("<script>window.__xss=1</script>");
    expect(chat.shadowRoot?.querySelector("pre code")?.textContent).toContain(
      "const x = 1;",
    );

    // Spin off task from bot reply, through its right-click menu
    expect(chat.shadowRoot?.querySelector('[data-action="spin-off-task"]')).toBeNull();
    chat.shadowRoot
      ?.querySelector('.bs-msg[data-msg-id="m_bot"]')
      ?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 20, clientY: 20 }));
    const spinBtn = chat.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-action="spin-off-task"][data-msg-id="m_bot"]',
    );
    expect(spinBtn).toBeTruthy();
    spinBtn?.click();

    await vi.waitFor(() => {
      const spawn = transport.calls.find((c) => c.cmd === "session_spawn_task");
      expect(spawn?.args?.distilled_brief).toContain("Here is a fix");
      expect(spawn?.args).not.toHaveProperty("prompt");
    });

    // Inline task_callback card
    chat.appendTaskCallback({
      task_session_id: "sess_spawned_1",
      title: "Fix tax",
      status: "completed",
      summary: "All tests pass",
      worktree_branch: "bs/main/fix-tax",
    });
    expect(
      chat.shadowRoot?.querySelector('[data-task-callback="sess_spawned_1"]'),
    ).toBeTruthy();
  });

  it("<bs-chat-pane> follows the latest message only while the user is at the bottom", async () => {
    // happy-dom has no layout: give every element a list of 1000 px in a view of 400 px.
    const proto = HTMLElement.prototype;
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => 1000 });
    Object.defineProperty(proto, "clientHeight", { configurable: true, get: () => 400 });
    try {
      transport.onInvoke("chat_send_message", (args) => ({
        session_id: "sess_chat_1",
        message: {
          msg_id: "m_user",
          sender_kind: "user",
          sender_id: "user",
          body: String(args?.body ?? ""),
          created_at_ms: 100,
        },
      }));
      const chat = new BsChatPane();
      chat.store = store;
      chat.client = client;
      chat.mode = "dm";
      chat.botId = "bot_main";
      chat.projectId = "proj_acme";
      document.body.appendChild(chat);

      const list = () => chat.shadowRoot!.querySelector<HTMLElement>(".bs-chat-scroll")!;
      const scrollTo = (top: number) => {
        const area = list();
        area.scrollTop = top;
        area.dispatchEvent(new Event("scroll"));
      };
      // Any world change renders the pane again (a Bot changes state, a turn streams).
      const worldChange = () => store.loadSnapshot(createSampleSnapshot());

      // At the bottom: a render keeps the latest message in view.
      expect(list().scrollTop).toBe(1000);
      worldChange();
      expect(list().scrollTop).toBe(1000);

      // The user scrolls up to read: renders leave the position alone.
      scrollTo(120);
      const before = list();
      worldChange();
      worldChange();
      expect(list()).not.toBe(before);
      expect(list().scrollTop).toBe(120);

      // A few pixels above the bottom still count as the bottom.
      scrollTo(590);
      worldChange();
      expect(list().scrollTop).toBe(1000);

      // Scrolled up again, then back to the bottom: following starts again.
      scrollTo(300);
      worldChange();
      expect(list().scrollTop).toBe(300);
      scrollTo(600);
      worldChange();
      expect(list().scrollTop).toBe(1000);

      // A message the user sends is always in view, also after scrolling up.
      scrollTo(50);
      worldChange();
      expect(list().scrollTop).toBe(50);
      const input = chat.shadowRoot!.querySelector<HTMLTextAreaElement>(
        '[data-field="chat-input"]',
      )!;
      input.value = "hello";
      input.dispatchEvent(new Event("input"));
      chat.shadowRoot!.querySelector<HTMLButtonElement>('[data-action="send-chat"]')!.click();
      await vi.waitFor(() => {
        expect(chat.shadowRoot!.querySelectorAll(".bs-msg").length).toBeGreaterThanOrEqual(1);
      });
      expect(list().scrollTop).toBe(1000);

      // Another Bot's conversation opens at its latest message.
      scrollTo(10);
      worldChange();
      expect(list().scrollTop).toBe(10);
      chat.botId = "bot_reviewer";
      expect(list().scrollTop).toBe(1000);
    } finally {
      delete (proto as unknown as Record<string, unknown>).scrollHeight;
      delete (proto as unknown as Record<string, unknown>).clientHeight;
    }
  });

  it("renders <bs-session-inspector> subagent tree, steer/cancel, and worktree diff/merge", async () => {
    transport.onInvoke("worktree_get_diff", () => ({
      changed_files: ["tax.rs"],
      porcelain_status: "",
      unified_diff: "--- a/tax.rs\n+++ b/tax.rs\n+round_half_up()",
    }));
    transport.onInvoke("worktree_merge", () => ({
      session_id: "sess_task_1",
      outcome: "merged",
      commit_sha: "abc1234",
      conflicting_files: [],
      worktree_removed: true,
      message: "Merged into HEAD at abc1234",
    }));

    const inspector = new BsSessionInspector();
    inspector.store = store;
    inspector.client = client;
    inspector.sessionId = "sess_task_1";
    document.body.appendChild(inspector);

    // Subagent tree
    expect(
      inspector.shadowRoot?.querySelector('[data-subagent-id="sub_root"]'),
    ).toBeTruthy();
    expect(
      inspector.shadowRoot?.querySelector('[data-subagent-id="sub_child"]'),
    ).toBeTruthy();

    // Embedded DAG
    expect(
      inspector.shadowRoot?.querySelector("bs-workflow-dag-view"),
    ).toBeTruthy();

    // Steer
    const steerInput = inspector.shadowRoot?.querySelector<HTMLInputElement>(
      '[data-field="steer-input"]',
    );
    if (steerInput) {
      steerInput.value = "Focus on edge cases";
      steerInput.dispatchEvent(new Event("input"));
    }
    inspector.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="steer-session"]')
      ?.click();
    await vi.waitFor(() => {
      expect(transport.calls.find((c) => c.cmd === "session_steer")?.args).toEqual(
        {
          session_id: "sess_task_1",
          instruction: "Focus on edge cases",
        },
      );
    });

    const q = <T extends Element = HTMLButtonElement>(sel: string): T | null =>
      inspector.shadowRoot?.querySelector<T>(sel) ?? null;

    // Cancel asks first; "Back" does nothing.
    q('[data-action="cancel-session"]')?.click();
    expect(q('[data-confirm="cancel"]')).toBeTruthy();
    q('[data-action="dismiss-confirm"]')?.click();
    expect(q("[data-confirm]")).toBeNull();
    expect(transport.calls.some((c) => c.cmd === "session_cancel")).toBe(false);

    q('[data-action="cancel-session"]')?.click();
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      expect(
        transport.calls.find((c) => c.cmd === "session_cancel")?.args,
      ).toEqual({ session_id: "sess_task_1" });
      expect(q('[data-action-result="cancel"]')?.textContent).toBe("Session cancelled.");
    });

    // Diff & Merge
    q('[data-action="load-diff"]')?.click();
    await vi.waitFor(() => {
      expect(q('[data-testid="worktree-diff"]')?.textContent).toContain("round_half_up()");
    });

    q('[data-action="merge-worktree"]')?.click();
    expect(transport.calls.some((c) => c.cmd === "worktree_merge")).toBe(false);
    expect(q('[data-confirm="merge"]')).toBeTruthy();
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.textContent).toContain("Merged into HEAD at abc1234");
      expect(res?.getAttribute("data-ok")).toBe("true");
    });
    expect(transport.calls.find((c) => c.cmd === "worktree_merge")?.args).toEqual({
      session_id: "sess_task_1",
      cleanup: true,
    });
  });

  it("<bs-session-inspector> discards through worktree_discard and reports a failed merge as a failure", async () => {
    const inspector = new BsSessionInspector();
    inspector.store = store;
    inspector.client = client;
    inspector.sessionId = "sess_task_1";
    document.body.appendChild(inspector);
    const q = <T extends Element = HTMLButtonElement>(sel: string): T | null =>
      inspector.shadowRoot?.querySelector<T>(sel) ?? null;

    // A merge the host refuses must not read as "discarded".
    transport.onInvoke("worktree_merge", () => {
      throw new Error("worktree has uncommitted changes");
    });
    q('[data-action="merge-worktree"]')?.click();
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.textContent).toContain("Merge failed: worktree has uncommitted changes");
      expect(res?.textContent).not.toContain("discarded");
    });

    // A conflict is a result, not a success.
    transport.onInvoke("worktree_merge", () => ({
      session_id: "sess_task_1",
      outcome: "conflict",
      commit_sha: null,
      conflicting_files: ["tax.rs"],
      worktree_removed: false,
      message: "Not merged: conflict in tax.rs. The merge was aborted; the worktree is kept.",
    }));
    q('[data-action="merge-worktree"]')?.click();
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.getAttribute("data-outcome")).toBe("conflict");
    });

    // Discard calls the real discard command, never worktree_merge.
    transport.onInvoke("worktree_discard", () => ({
      session_id: "sess_task_1",
      outcome: "discarded",
      commit_sha: null,
      conflicting_files: [],
      worktree_removed: true,
      message: "Discarded: worktree and branch bs/main/x deleted; nothing was merged.",
    }));
    const mergeCalls = transport.calls.filter((c) => c.cmd === "worktree_merge").length;
    q('[data-action="discard-worktree"]')?.click();
    expect(q('[data-confirm="discard"]')?.textContent).toContain("cannot be undone");
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      expect(q('[data-action-result="discard"]')?.textContent).toContain("nothing was merged");
    });
    expect(transport.calls.find((c) => c.cmd === "worktree_discard")?.args).toEqual({
      session_id: "sess_task_1",
    });
    expect(transport.calls.filter((c) => c.cmd === "worktree_merge").length).toBe(mergeCalls);
  });

  it("shows workflow files that failed to load next to valid items (desktop `descriptor` wire shape)", async () => {
    transport.onInvoke("catalog_list", () => [
      {
        descriptor: {
          catalog_id: "workflows",
          plugin_id: "plugin-workflows",
          title: "Workflows",
          launch_schema: [],
        },
        items: [{ id: "code-review", title: "Automated Branch Review", inputs: [] }],
        load_errors: [
          { file: "broken.yaml", reason: "missing field `name`" },
          { file: "<img src=x onerror=alert(1)>.yaml", reason: "unknown variant" },
        ],
      },
    ]);

    const launcher = new BsCatalogLauncher();
    launcher.store = store;
    launcher.client = client;
    document.body.appendChild(launcher);

    await vi.waitFor(() => {
      expect(
        launcher.shadowRoot?.querySelector('[data-catalog-errors="workflows"]'),
      ).toBeTruthy();
    });
    const box = launcher.shadowRoot!.querySelector('[data-catalog-errors="workflows"]')!;
    expect(box.textContent).toContain("2 workflow files could not be loaded");
    expect(box.textContent).toContain("broken.yaml");
    expect(box.textContent).toContain("missing field `name`");
    // File names are rendered as text, never as HTML.
    expect(box.querySelector("img")).toBeNull();
    // The valid workflow is still listed and selectable.
    expect(
      launcher.shadowRoot?.querySelector('[data-item-id="code-review"]'),
    ).toBeTruthy();
  });

  it("<bs-package-manager> reports queued approvals and validation failures for .zip imports", async () => {
    transport.onInvoke("package_list_all", () => []);
    const pm = new BsPackageManager();
    pm.store = store;
    pm.client = client;
    document.body.appendChild(pm);

    transport.onInvoke("package_import_zip", () => ({
      outcome: "queued_for_approval",
      req_id: "chg_1",
      package_id: "acme.neon",
      permission_delta: {},
    }));
    await pm.importZip("neon.zip", "UEs=");
    expect(pm.shadowRoot?.textContent).toContain(
      "Import of acme.neon is waiting for your approval",
    );

    transport.onInvoke("package_import_zip", () => ({
      outcome: "validation_failed",
      errors: ["reserved namespace"],
    }));
    await pm.importZip("fake.zip", "UEs=");
    expect(pm.shadowRoot?.textContent).toContain("Import rejected: reserved namespace");
  });

  it("<bs-bot-workspace-editor> tells the user when a save waits for Core approval", async () => {
    transport.onInvoke("bot_read_workspace", () => ({
      bot_id: "bot_main",
      soul_md: "# Soul",
      agents_md: "# Agents",
      bot_toml: 'name = "Main"\nharness = "claude"\n',
      recent_memories: [],
    }));
    transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "abc",
      workspace_path: "/tmp/bot_main",
      pending_config_trust: true,
    }));
    const editor = new BsBotWorkspaceEditor();
    editor.store = store;
    editor.client = client;
    document.body.appendChild(editor);
    editor.botId = "bot_main";
    await vi.waitFor(() => {
      expect(transport.calls.some((c) => c.cmd === "bot_read_workspace")).toBe(true);
    });
    await editor.saveWorkspace();
    expect(editor.shadowRoot?.textContent).toContain(
      "Confirm this change in the Bot Swarm approval window",
    );
  });

  it("renders <bs-catalog-launcher> for all LaunchParamField types and calls catalog_launch", async () => {
    transport.onInvoke("catalog_list", () => [
      {
        catalog: {
          catalog_id: "workflows",
          plugin_id: "plugin-workflows",
          title: "Workflows",
          launch_schema: [
            { name: "project", label: "Project", kind: "project", required: true },
            { name: "bot", label: "Bot", kind: "bot", required: true },
            {
              name: "isolate_worktree",
              label: "Isolate Worktree",
              kind: "boolean",
              required: false,
              default: true,
            },
          ],
        },
        items: [
          {
            id: "post-merge-verify",
            title: "Post Merge Verify",
            description: "Runs verification DAG",
            inputs: [
              { name: "prompt", label: "Prompt", kind: "prompt", required: true },
              { name: "files", label: "Files", kind: "file_list", required: false },
              {
                name: "context",
                label: "Context Items",
                kind: "context_items",
                required: false,
              },
              {
                name: "mode",
                label: "Mode",
                kind: "select",
                options: ["fast", "thorough"],
                required: true,
              },
              { name: "tag", label: "Tag", kind: "text", required: false },
              { name: "retries", label: "Retries", kind: "number", required: false, default: 2 },
            ],
          },
        ],
      },
    ]);
    transport.onInvoke("catalog_launch", () => ({
      session_id: "sess_wf_1",
      status: "queued",
      workflow_id: "code-review",
    }));

    const launcher = new BsCatalogLauncher();
    launcher.store = store;
    launcher.client = client;
    document.body.appendChild(launcher);

    await vi.waitFor(() => {
      expect(
        launcher.shadowRoot?.querySelector('[data-field-name="prompt"]'),
      ).toBeTruthy();
    });

    for (const kind of [
      "project",
      "bot",
      "boolean",
      "prompt",
      "file_list",
      "context_items",
      "select",
      "text",
      "number",
    ]) {
      expect(
        launcher.shadowRoot?.querySelector(`[data-field-kind="${kind}"]`),
      ).toBeTruthy();
    }

    const promptEl = launcher.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-input="prompt"]',
    );
    if (promptEl) {
      promptEl.value = "Verify PR #42";
      promptEl.dispatchEvent(new Event("input"));
    }
    const filesEl = launcher.shadowRoot?.querySelector<HTMLInputElement>(
      '[data-input="files"]',
    );
    if (filesEl) {
      filesEl.value = "src/main.rs, tests/tax.rs";
      filesEl.dispatchEvent(new Event("input"));
    }

    launcher.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="launch-catalog-item"]')
      ?.click();

    await vi.waitFor(() => {
      const launchCall = transport.calls.find(
        (c) => c.cmd === "catalog_launch",
      );
      expect(launchCall?.args).toMatchObject({
        catalog_id: "workflows",
        item_id: "post-merge-verify",
        params: {
          project: "proj_acme",
          bot: "bot_main",
          isolate_worktree: true,
          prompt: "Verify PR #42",
          files: ["src/main.rs", "tests/tax.rs"],
          mode: "fast",
          retries: 2,
        },
      });
    });
  });

  it("renders <bs-workflow-dag-view> SVG for branched & looping steps", () => {
    const dag = new BsWorkflowDagView();
    dag.store = store;
    dag.steps = [
      { step_id: "init", label: "Init", status: "completed", depends_on: [], iteration: 1 },
      { step_id: "lint", label: "Lint", status: "completed", depends_on: ["init"], iteration: 1 },
      { step_id: "test", label: "Test Loop", status: "running", depends_on: ["init"], iteration: 3 },
      { step_id: "ship", label: "Ship", status: "pending", depends_on: ["lint", "test"], iteration: 0 },
    ];
    document.body.appendChild(dag);

    const svg = dag.shadowRoot?.querySelector("svg");
    expect(svg).toBeTruthy();
    expect(dag.shadowRoot?.querySelectorAll(".bs-dag-node")).toHaveLength(4);
    expect(dag.shadowRoot?.querySelector('[data-edge="init->lint"]')).toBeTruthy();
    expect(dag.shadowRoot?.querySelector('[data-edge="test->ship"]')).toBeTruthy();
    expect(dag.shadowRoot?.querySelector('[data-loop-step="test"]')).toBeTruthy();
  });

  it("loads and saves <bs-bot-workspace-editor> and supports adding [[triggers]]", async () => {
    transport.onInvoke("bot_read_workspace", () => ({
      bot_id: "bot_main",
      soul_md: "# Soul",
      agents_md: "# Agents",
      bot_toml: 'name = "Main"\nharness = "claude"\nmax_concurrent_sessions = 4\n',
      manifest: {
        id: "bot_main",
        name: "Main",
        harness: "claude",
        max_concurrent_sessions: 4,
        triggers: [],
        allowed_secrets: [],
      },
      project_id: "proj_acme",
      workspace_path: "/tmp/bot_main",
      recent_memories: [{ file_name: "notes.md", content: "Remember tax rules", modified_ms: 1 }],
    }));
    transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "1234567890abcdef",
      workspace_path: "/tmp/bot_main",
      pending_config_trust: false,
    }));

    const editor = new BsBotWorkspaceEditor();
    editor.store = store;
    editor.client = client;
    editor.botId = "bot_main";
    document.body.appendChild(editor);

    await vi.waitFor(() => {
      const ta = editor.shadowRoot?.querySelector<HTMLTextAreaElement>(
        '[data-editor-tab="soul"]',
      );
      expect(ta?.value).toBe("# Soul");
    });

    const soulTa = editor.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-editor-tab="soul"]',
    );
    if (soulTa) {
      soulTa.value = "# Updated Soul";
      soulTa.dispatchEvent(new Event("input"));
    }

    // Switch to triggers tab and add trigger
    editor.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-tab="triggers"]')
      ?.click();
    editor.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="add-trigger"]')
      ?.click();

    editor.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="save-workspace"]')
      ?.click();

    await vi.waitFor(() => {
      const saveCall = transport.calls.find(
        (c) => c.cmd === "bot_save_workspace",
      );
      expect(saveCall?.args?.soul_md).toBe("# Updated Soul");
      expect(String(saveCall?.args?.bot_toml)).toContain("[[triggers]]");
      expect(saveCall?.args?.project_id).toBe("proj_acme");
    });
    await vi.waitFor(() => {
      expect(editor.shadowRoot?.textContent).toContain("Saved & trusted (1234567890ab)");
    });
    editor.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-tab="memory"]')
      ?.click();
    expect(editor.shadowRoot?.textContent).toContain("notes.md");
    expect(editor.shadowRoot?.textContent).toContain("Remember tax rules");
  });

  it("renders <bs-plugin-settings-form> and saves values", async () => {
    transport.onInvoke("plugin_save_settings", () => null);

    const form = new BsPluginSettingsForm();
    form.store = store;
    form.client = client;
    form.pluginId = "skin-classic";
    form.schema = {
      theme_mode: {
        type: "select",
        label: "Theme",
        options: ["dark", "light"],
        default: "dark",
      },
      poll_ms: {
        type: "integer",
        label: "Poll MS",
        default: 500,
      },
      compact: {
        type: "boolean",
        label: "Compact",
        default: false,
      },
    };
    document.body.appendChild(form);

    const chk = form.shadowRoot?.querySelector<HTMLInputElement>(
      '[data-setting-input="compact"]',
    );
    if (chk) {
      chk.checked = true;
      chk.dispatchEvent(new Event("change"));
    }

    form.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="save-settings"]')
      ?.click();

    await vi.waitFor(() => {
      const saveCall = transport.calls.find(
        (c) => c.cmd === "plugin_save_settings",
      );
      expect(saveCall?.args).toEqual({
        plugin_id: "skin-classic",
        values: {
          theme_mode: "dark",
          poll_ms: 500,
          compact: true,
        },
      });
    });
  });

  it("controls <bs-drawer-host> via DrawerController and Escape key", () => {
    const host = new BsDrawerHost();
    host.store = store;
    host.client = client;
    document.body.appendChild(host);

    const drawer = new DrawerController(host, store, client);
    drawer.openBotChat("bot_main", { projectId: "proj_acme" });
    expect(host.state).toMatchObject({ open: true, kind: "bot_chat" });
    expect(host.shadowRoot?.querySelector("bs-chat-pane")).toBeTruthy();

    drawer.openSessionInspector("sess_task_1");
    expect(host.state.kind).toBe("session_inspector");

    drawer.openWorkflowLauncher("proj_acme");
    expect(host.state.kind).toBe("workflow_launcher");

    drawer.openBotEditor("bot_main");
    expect(host.state.kind).toBe("bot_editor");

    drawer.openContextManager("proj_acme");
    expect(host.state.kind).toBe("context_manager");

    drawer.openPackageManager();
    expect(host.state.kind).toBe("package_manager");

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(host.state.open).toBe(false);
  });

  it("supports switcher, context mounts, roster, and package manager graduation/PR", async () => {
    transport.onInvoke("project_save_manifest", (args) => ({
      project_id: (args?.manifest as { project_id: string }).project_id,
      sha256: "abc",
      project_toml_path: "/tmp/project.toml",
      pending_config_trust: false,
    }));
    transport.onInvoke("package_list_all", () => [
      {
        id: "skin-classic-dashboard",
        name: "Classic Dashboard",
        kind: "skin",
        version: "0.1.0",
        layer: "local",
        upgrade_status: {
          status: "graduation_ready",
          package_id: "skin-classic-dashboard",
          local_hash: "abc",
          bundled_hash: "abc",
        },
        has_snapshots: true,
      },
    ]);
    transport.onInvoke("package_graduate_override", () => null);
    transport.onInvoke("package_submit_upstream_pr", () => ({
      request_id: "req_1",
      package_id: "skin-classic-dashboard",
      file_count: 3,
      redaction_count: 1,
      state: "awaiting_approval",
    }));
    transport.onInvoke("package_upstream_pr_status", () => ({
      request_id: "req_1",
      package_id: "skin-classic-dashboard",
      file_count: 3,
      redaction_count: 1,
      state: "submitted",
      pr_number: 17,
      pr_url: "https://github.com/bot-swarm/packages/pull/17",
    }));

    const switcher = new BsNodeProjectSwitcher();
    switcher.store = store;
    switcher.client = client;
    document.body.appendChild(switcher);
    expect(
      switcher.shadowRoot?.querySelector('[data-node-id="node_local"]'),
    ).toBeTruthy();

    const roster = new BsBotRoster();
    roster.store = store;
    roster.client = client;
    document.body.appendChild(roster);
    expect(
      roster.shadowRoot?.querySelector('[data-bot-id="bot_main"]'),
    ).toBeTruthy();

    const mounts = new BsContextMountsManager();
    mounts.store = store;
    mounts.client = client;
    mounts.projectId = "proj_acme";
    document.body.appendChild(mounts);
    const pathInp = mounts.shadowRoot?.querySelector<HTMLInputElement>(
      '[data-mount-field="path"]',
    );
    if (pathInp) {
      pathInp.value = "/Users/dev/acme";
      pathInp.dispatchEvent(new Event("input"));
    }
    mounts.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="add-mount"]')
      ?.click();
    mounts.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="save-mounts"]')
      ?.click();

    await vi.waitFor(() => {
      expect(
        transport.calls.some((c) => c.cmd === "project_save_manifest"),
      ).toBe(true);
    });

    const pkgMgr = new BsPackageManager();
    pkgMgr.store = store;
    pkgMgr.client = client;
    document.body.appendChild(pkgMgr);

    await vi.waitFor(() => {
      expect(
        pkgMgr.shadowRoot?.querySelector('[data-testid="graduation-banner"]'),
      ).toBeTruthy();
    });

    pkgMgr.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="graduate-override"]')
      ?.click();
    await vi.waitFor(() => {
      expect(
        transport.calls.some((c) => c.cmd === "package_graduate_override"),
      ).toBe(true);
    });

    pkgMgr.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="open-pr-form"]')
      ?.click();
    pkgMgr.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="submit-upstream-pr"]')
      ?.click();
    await vi.waitFor(() => {
      expect(
        transport.calls.some((c) => c.cmd === "package_submit_upstream_pr"),
      ).toBe(true);
    });
    // The skin sends the request under `input` and never a token.
    const submit = transport.calls.find((c) => c.cmd === "package_submit_upstream_pr");
    const sent = JSON.stringify(submit?.args ?? {});
    expect(sent).toContain('"input"');
    expect(sent).not.toContain("token");
    await vi.waitFor(() => {
      expect(pkgMgr.shadowRoot?.textContent ?? "").toContain("waits for your approval");
    });
    // After the user submits in the approval window, the skin shows the PR.
    await vi.waitFor(
      () => {
        expect(pkgMgr.shadowRoot?.textContent ?? "").toContain("Opened PR #17");
      },
      { timeout: 5000 },
    );
  });

  it("<bs-active-sessions-rail> keeps finished tasks in one collapsed group at the end", () => {
    const snap = createSampleSnapshot();
    const task = snap.sessions.find((s) => s.id === "sess_task_1")!;
    snap.sessions.push(
      { ...task, id: "sess_done_1", title: "Done one", state: "completed", progress: null },
      { ...task, id: "sess_done_2", title: "Broke", state: "failed", progress: null },
    );
    store.loadSnapshot(snap);

    const rail = new BsActiveSessionsRail();
    rail.store = store;
    rail.client = client;
    rail.projectId = "proj_acme";
    document.body.appendChild(rail);
    const root = rail.shadowRoot!;

    // Running tasks show; the badge counts only them.
    expect(root.querySelector('[data-session-id="sess_task_1"]')).toBeTruthy();
    expect(root.querySelector(".bs-rail-head .bs-badge")?.textContent).toBe("1");
    // Finished tasks are hidden behind one row, which is the last thing in the rail.
    expect(root.querySelector('[data-session-id="sess_done_1"]')).toBeNull();
    const toggle = root.querySelector<HTMLButtonElement>('[data-action="toggle-finished"]')!;
    expect(toggle.textContent).toContain("Completed (2)");
    expect(toggle.textContent).toContain("1 failed");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(root.querySelector(".bs-rail")?.lastElementChild?.getAttribute("data-testid")).toBe(
      "rail-done",
    );

    toggle.click();
    const opened = root.querySelector<HTMLButtonElement>('[data-action="toggle-finished"]')!;
    expect(opened.getAttribute("aria-expanded")).toBe("true");
    expect(root.querySelector('[data-testid="rail-done"] [data-session-id="sess_done_1"]')).toBeTruthy();
    expect(root.querySelector('[data-testid="rail-done"] [data-session-id="sess_done_2"]')).toBeTruthy();
    // The group already says "Completed"; a completed card does not repeat it, a failed one says so.
    const meta = (id: string) =>
      root.querySelector(`[data-session-id="${id}"] .bs-session-meta`)?.textContent ?? "";
    expect(meta("sess_done_1")).not.toContain("completed");
    expect(meta("sess_done_2")).toContain("failed");
  });

  it("supports <bs-active-sessions-rail>, group chat mode, and remaining SkinSdkClient IPC methods", async () => {
    transport.onInvoke("group_chat_post", () => ({
      msg_id: "gmsg_1",
      woken_bots: ["bot_reviewer"],
      paused_for_turn_limit: false,
    }));
    transport.onInvoke("skin_list_available", () => [
      {
        id: "skin-classic-dashboard",
        name: "Classic Dashboard",
        version: "0.1.0",
        layer: "bundled",
        active: true,
      },
    ]);

    const rail = new BsActiveSessionsRail();
    rail.store = store;
    rail.client = client;
    rail.projectId = "proj_acme";
    document.body.appendChild(rail);

    const selected = vi.fn();
    rail.addEventListener("bs-session-select", selected);
    const sessBtn = rail.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-session-id="sess_task_1"]',
    );
    expect(sessBtn).toBeTruthy();
    sessBtn?.click();
    expect(selected).toHaveBeenCalledTimes(1);

    // Stop is a real button that asks once more and shows a failure.
    transport.onInvoke("session_cancel", () => {
      throw new Error("session already finished");
    });
    const stopBtn = (): HTMLButtonElement | null =>
      rail.shadowRoot?.querySelector<HTMLButtonElement>(
        '[data-session-id="sess_task_1"] button[data-action="stop-session"]',
      ) ?? null;
    expect(stopBtn()?.tagName).toBe("BUTTON");
    stopBtn()?.click();
    expect(transport.calls.some((c) => c.cmd === "session_cancel")).toBe(false);
    expect(stopBtn()?.getAttribute("data-confirming")).toBe("true");
    expect(selected).toHaveBeenCalledTimes(1);
    stopBtn()?.click();
    await vi.waitFor(() => {
      const res = rail.shadowRoot?.querySelector('[data-testid="rail-result"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.textContent).toBe("Stop failed: session already finished");
    });

    const groupChat = new BsChatPane();
    groupChat.store = store;
    groupChat.client = client;
    groupChat.mode = "group";
    groupChat.projectId = "proj_acme";
    groupChat.channelId = "engineering";
    document.body.appendChild(groupChat);

    const input = groupChat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    if (input) {
      input.value = "Check @reviewer please";
      input.dispatchEvent(new Event("input"));
    }
    groupChat.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="send-chat"]')
      ?.click();

    await vi.waitFor(() => {
      expect(transport.calls.find((c) => c.cmd === "group_chat_post")?.args).toEqual({
        channel_id: "engineering",
        project_id: "proj_acme",
        body: "Check @reviewer please",
      });
    });

    await client.skin_set_hit_regions({ polygons: [[[0, 0], [100, 0], [100, 100]]] });
    const skins = await client.skin_list_available();
    expect(skins[0].id).toBe("skin-classic-dashboard");
    await client.skin_activate({ skin_id: "skin-classic-dashboard" });
    await client.package_import_zip({ filename: "custom.zip", bytes_base64: "UEs=" });
    await client.package_rollback({ package_id: "skin-classic-dashboard" });
    await client.providers_open_window();
    await client.settings_open_window();
    expect(transport.calls.find((c) => c.cmd === "settings_open_window")?.args).toBeUndefined();
    expect(transport.calls.map((c) => c.cmd)).toEqual(
      expect.arrayContaining([
        "settings_open_window",
        "skin_set_hit_regions",
        "skin_list_available",
        "skin_activate",
        "package_import_zip",
        "package_rollback",
        "providers_open_window",
      ]),
    );
    expect(
      transport.calls.find((c) => c.cmd === "providers_open_window")?.args,
    ).toBeUndefined();
  });
  it("replaces world state on a bs://world-resync snapshot (review-3 R21)", async () => {
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    await store.connect();
    expect(store.getSessions().length).toBeGreaterThan(0);

    const resync = createSampleSnapshot();
    resync.sessions = [];
    transport.emitEvent("bs://world-resync", resync);
    expect(store.getSessions()).toEqual([]);
    store.disconnect();
  });
  it("creates a Project with context folders and chosen Bots from the New Project popup", async () => {
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    transport.onInvoke("project_save_manifest", (args) => ({
      project_id: (args as { manifest: { project_id: string } }).manifest.project_id,
      project_toml_path: "/tmp/project.toml",
      pending_config_trust: false,
    }));
    await store.connect();
    const host = new BsDrawerHost();
    host.store = store;
    host.client = client;
    document.body.appendChild(host);
    const dialog = host.openProjectCreator();
    let created: string | undefined;
    dialog.addEventListener("bs-project-created", (ev) => {
      created = (ev as CustomEvent<{ projectId: string }>).detail.projectId;
    });
    await vi.waitFor(() => expect(dialog.shadowRoot?.querySelector('[data-field="new-project-name"]')).toBeTruthy());
    const q = <T extends Element>(sel: string): T => dialog.shadowRoot!.querySelector<T>(sel)!;
    const name = q<HTMLInputElement>('[data-field="new-project-name"]');
    name.value = "Web Relaunch";
    name.dispatchEvent(new Event("input"));
    const folder = q<HTMLInputElement>('[data-field="project-folder"]');
    folder.value = "~/code/site";
    folder.dispatchEvent(new Event("input"));
    q<HTMLButtonElement>('[data-action="add-folder"]').click();
    const boxes = dialog.shadowRoot!.querySelectorAll<HTMLInputElement>("input[data-bot-id]");
    expect(boxes.length).toBeGreaterThan(0);
    // All Bots start selected; untick the first one.
    boxes[0].checked = false;
    boxes[0].dispatchEvent(new Event("change"));
    const dropped = boxes[0].dataset.botId;
    q<HTMLButtonElement>('[data-action="create-project"]').click();
    await vi.waitFor(() => expect(created).toBe("proj_web_relaunch"));
    const save = transport.calls.find((c) => c.cmd === "project_save_manifest");
    const manifest = (save?.args as { manifest: { context: unknown[]; bots: string[] } }).manifest;
    expect(manifest.context).toEqual([{ kind: "local_dir", path: "~/code/site" }]);
    expect(manifest.bots).not.toContain(dropped);
    expect(manifest.bots.length).toBe(boxes.length - 1);
    // The popup closed itself.
    expect(host.state.open).toBe(false);
    store.disconnect();
  });

  it("streams the bot reply into <bs-chat-pane> from World deltas after an enqueue-only send", async () => {
    transport.onInvoke("chat_send_message", () => ({
      session_id: "sess_stream_1",
      output_text: "",
      summary: "",
      final_state: "queued",
    }));
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    await store.connect();

    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "dm";
    chat.botId = "bot_main";
    chat.projectId = "proj_acme";
    document.body.appendChild(chat);

    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    if (!input) throw new Error("missing input");
    input.value = "Summarize status";
    input.dispatchEvent(new Event("input"));
    chat.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="send-chat"]')
      ?.click();
    await vi.waitFor(() => {
      expect(chat.sessionId).toBe("sess_stream_1");
    });

    transport.emitEvent("bs://world-delta", {
      type: "session_output_delta",
      session_id: "sess_stream_1",
      turn_id: "turn_1",
      channel: "assistant",
      text: "Partial **answer**",
    });
    await vi.waitFor(() => {
      const bot = chat.shadowRoot?.querySelector('[data-msg-id="turn_turn_1"]');
      expect(bot?.textContent).toContain("Partial");
      // The Bot is working: the "working" row shows, and a DM has no author line per reply.
      expect(chat.shadowRoot?.querySelector('[data-testid="bot-working"]')).toBeTruthy();
      expect(bot?.querySelector(".bs-msg-author")).toBeNull();
    });

    // While the turn runs, the composer offers Queue / Steer; Steer calls session_steer.
    expect(chat.shadowRoot?.querySelector('[data-testid="delivery-toggle"]')).toBeTruthy();
    chat.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-delivery="steer"]')
      ?.click();
    const input2 = chat.shadowRoot!.querySelector<HTMLTextAreaElement>('[data-field="chat-input"]')!;
    input2.value = "Focus on the tests";
    input2.dispatchEvent(new Event("input"));
    chat.shadowRoot!.querySelector<HTMLButtonElement>('[data-action="send-chat"]')!.click();
    await vi.waitFor(() => {
      const steer = transport.calls.find((c) => c.cmd === "session_steer");
      expect(steer?.args).toEqual({ session_id: "sess_stream_1", instruction: "Focus on the tests" });
      expect(chat.shadowRoot?.querySelector('[data-delivery="steer"].bs-msg-delivery')).toBeTruthy();
    });
    expect(transport.calls.filter((c) => c.cmd === "chat_send_message").length).toBe(1);

    transport.emitEvent("bs://world-delta", {
      type: "session_turn_finished",
      session_id: "sess_stream_1",
      turn_id: "turn_1",
      final_state: "completed",
      output_text: "Final answer",
    });
    await vi.waitFor(() => {
      const bot = chat.shadowRoot?.querySelector('[data-msg-id="turn_turn_1"]');
      expect(bot?.textContent).toContain("Final answer");
      expect(chat.shadowRoot?.querySelector('[data-testid="bot-working"]')).toBeNull();
      expect(chat.shadowRoot?.querySelector('[data-testid="delivery-toggle"]')).toBeNull();
    });
    // Two user messages (the second one steered) and one bot turn.
    expect(chat.shadowRoot?.querySelectorAll(".bs-msg").length).toBe(3);
    store.disconnect();
  });

  it("keeps a separate session and transcript per bot and project in <bs-chat-pane> (review-3 U4)", async () => {
    let n = 0;
    transport.onInvoke("chat_send_message", (args) => ({
      session_id: `sess_${String(args?.bot_id)}_${++n}`,
      output_text: "",
      summary: "",
      final_state: "queued",
    }));
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "dm";
    chat.projectId = "proj_acme";
    chat.botId = "bot_main";
    document.body.appendChild(chat);

    const send = async (text: string): Promise<void> => {
      const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
        '[data-field="chat-input"]',
      );
      if (!input) throw new Error("missing input");
      input.value = text;
      input.dispatchEvent(new Event("input"));
      await chat.sendCurrentDraft();
    };
    const sendArgs = (): Record<string, unknown> | undefined =>
      transport.calls.filter((c) => c.cmd === "chat_send_message").at(-1)?.args;

    await send("Secret for main");
    expect(chat.sessionId).toBe("sess_bot_main_1");
    expect(chat.shadowRoot?.textContent).toContain("Secret for main");

    // Switching Bot shows an empty transcript and starts a new session.
    chat.botId = "bot_reviewer";
    expect(chat.sessionId).toBeUndefined();
    expect(chat.messages).toEqual([]);
    expect(chat.shadowRoot?.textContent).not.toContain("Secret for main");
    await send("Hi reviewer");
    expect(sendArgs()).toMatchObject({ bot_id: "bot_reviewer", session_id: null });
    expect(chat.sessionId).toBe("sess_bot_reviewer_2");

    // Switching Project does the same for the same Bot.
    chat.projectId = "proj_other";
    expect(chat.sessionId).toBeUndefined();
    expect(chat.messages).toEqual([]);

    // Coming back restores the first conversation and continues its session.
    chat.projectId = "proj_acme";
    chat.botId = "bot_main";
    expect(chat.sessionId).toBe("sess_bot_main_1");
    expect(chat.shadowRoot?.textContent).toContain("Secret for main");
    await send("More for main");
    expect(sendArgs()).toMatchObject({ bot_id: "bot_main", session_id: "sess_bot_main_1" });
  });

  it("marks a failed chat send as not sent with Retry and gives the draft back (review-3 U23)", async () => {
    let fail = true;
    transport.onInvoke("chat_send_message", () => {
      if (fail) throw new Error("host unreachable");
      return { session_id: "sess_ok", output_text: "", summary: "", final_state: "queued" };
    });
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.projectId = "proj_acme";
    chat.botId = "bot_main";
    document.body.appendChild(chat);
    const input = (): HTMLTextAreaElement | null | undefined =>
      chat.shadowRoot?.querySelector<HTMLTextAreaElement>('[data-field="chat-input"]');
    const box = input();
    if (!box) throw new Error("missing input");
    box.value = "Important text";
    box.dispatchEvent(new Event("input"));
    await chat.sendCurrentDraft();

    const failed = chat.shadowRoot?.querySelector('.bs-msg[data-failed="true"]');
    expect(failed?.textContent).toContain("Important text");
    expect(failed?.textContent).toContain("Not sent");
    expect(chat.shadowRoot?.querySelector(".bs-error")?.textContent).toBe("host unreachable");
    expect(input()?.value).toBe("Important text");

    fail = false;
    const retry = chat.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-action="retry-send"]',
    );
    expect(retry).toBeTruthy();
    retry?.click();
    await vi.waitFor(() => {
      expect(chat.sessionId).toBe("sess_ok");
    });
    expect(chat.shadowRoot?.querySelector('[data-failed="true"]')).toBeNull();
    expect(chat.messages.filter((m) => m.body === "Important text")).toHaveLength(1);
    // Retry sent the restored draft, so the composer is empty again.
    expect(input()?.value).toBe("");
    expect(chat.shadowRoot?.querySelector(".bs-error")).toBeNull();
  });

  it("renders after history loads while focus is in another shadow tree, and not after removal", async () => {
    let release: (v: unknown) => void = () => {};
    transport.onInvoke(
      "chat_history",
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    const history = {
      session_id: "sess_old",
      messages: [
        {
          msg_id: "ev_1",
          sender_kind: "bot",
          sender_id: "bot_main",
          sender_name: "Main",
          body: "Stored answer",
          created_at_ms: 1,
          mentions: [],
          task_callback: null,
        },
      ],
    };
    // A drawer-like host: focus sits on its own dialog, and the chat pane lives inside it.
    const shell = document.createElement("div");
    const shellRoot = shell.attachShadow({ mode: "open" });
    const dialog = document.createElement("button");
    shellRoot.appendChild(dialog);
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "dm";
    chat.projectId = "proj_acme";
    chat.botId = "bot_main";
    shellRoot.appendChild(chat);
    document.body.appendChild(shell);
    dialog.focus();
    await vi.waitFor(() => {
      expect(transport.calls.some((c) => c.cmd === "chat_history")).toBe(true);
    });
    release(history);
    await vi.waitFor(() => {
      expect(chat.shadowRoot?.querySelector('[data-msg-id="ev_1"]')).toBeTruthy();
    });

    // The composer keeps its focus across a re-render.
    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    input?.focus();
    chat.addMessage({
      msg_id: "m_local",
      sender_kind: "user",
      sender_id: "user",
      body: "local",
      created_at_ms: 2,
    });
    const nextInput = chat.shadowRoot?.querySelector('[data-field="chat-input"]');
    expect(nextInput).not.toBe(input);
    expect(chat.shadowRoot?.activeElement).toBe(nextInput);

    // A load that finishes after the pane left the page does not render it.
    const pending = chat.loadHistory();
    shellRoot.removeChild(chat);
    const render = vi.spyOn(chat as unknown as { render(): void }, "render");
    release(history);
    await pending;
    expect(render).not.toHaveBeenCalled();
  });

  it("loads a bot's stored chat and continues its session (review-3 U5)", async () => {
    transport.onInvoke("chat_history", (args) =>
      args?.bot_id === "bot_main"
        ? {
            session_id: "sess_old",
            messages: [
              {
                msg_id: "ev_1",
                sender_kind: "user",
                sender_id: "user",
                sender_name: "You",
                body: "Yesterday's question",
                created_at_ms: 1,
                mentions: [],
                task_callback: null,
              },
              {
                msg_id: "ev_2",
                sender_kind: "bot",
                sender_id: "bot_main",
                sender_name: "Main",
                body: "## Answer\n1. first\n2. second",
                created_at_ms: 2,
                mentions: [],
                task_callback: null,
              },
            ],
          }
        : { session_id: null, messages: [] },
    );
    transport.onInvoke("chat_send_message", () => ({
      session_id: "sess_old",
      output_text: "",
      summary: "",
      final_state: "queued",
    }));
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "dm";
    chat.projectId = "proj_acme";
    chat.botId = "bot_main";
    document.body.appendChild(chat);

    await vi.waitFor(() => {
      expect(chat.sessionId).toBe("sess_old");
      expect(chat.shadowRoot?.querySelector('[data-msg-id="ev_2"] h2')?.textContent).toBe(
        "Answer",
      );
    });
    expect(chat.shadowRoot?.querySelectorAll('[data-msg-id="ev_2"] ol li').length).toBe(2);
    expect(
      transport.calls.filter((c) => c.cmd === "chat_history").map((c) => c.args),
    ).toEqual([{ bot_id: "bot_main", project_id: "proj_acme", session_id: null }]);

    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    if (!input) throw new Error("missing input");
    input.value = "Follow-up";
    input.dispatchEvent(new Event("input"));
    await chat.sendCurrentDraft();
    expect(
      transport.calls.filter((c) => c.cmd === "chat_send_message").at(-1)?.args,
    ).toMatchObject({ session_id: "sess_old" });

    // Another Bot loads its own (empty) history.
    chat.botId = "bot_reviewer";
    await vi.waitFor(() => {
      expect(transport.calls.filter((c) => c.cmd === "chat_history")).toHaveLength(2);
    });
    expect(chat.sessionId).toBeUndefined();
    expect(chat.messages).toEqual([]);
  });

  it("shows group chat history and the woken bots' replies (review-3 U5)", async () => {
    const stored = [
      {
        msg_id: "msg_1",
        sender_kind: "user",
        sender_id: "user",
        sender_name: "You",
        body: "Earlier hello",
        created_at_ms: 1,
        mentions: [],
        task_callback: null,
      },
    ];
    transport.onInvoke("group_chat_history", () => structuredClone(stored));
    transport.onInvoke("group_chat_post", (args) => {
      stored.push({ ...stored[0], msg_id: "msg_2", body: String(args?.body), created_at_ms: 2 });
      return {
        msg_id: "msg_2",
        woken_bots: ["bot_main"],
        woken_sessions: [],
        paused_for_turn_limit: false,
        consecutive_bot_turns: 0,
      };
    });
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    await store.connect();

    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "group";
    chat.projectId = "proj_acme";
    chat.channelId = "workspace";
    document.body.appendChild(chat);
    await vi.waitFor(() => {
      expect(chat.shadowRoot?.querySelector('[data-msg-id="msg_1"]')?.textContent).toContain(
        "Earlier hello",
      );
    });

    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    if (!input) throw new Error("missing input");
    input.value = "@main what changed?";
    input.dispatchEvent(new Event("input"));
    await chat.sendCurrentDraft();
    await vi.waitFor(() => {
      expect(chat.shadowRoot?.querySelectorAll('.bs-msg[data-msg-id="msg_2"]').length).toBe(1);
    });

    // The woken Bot answers in the channel; the host reports it as a group_message flow.
    stored.push({
      msg_id: "msg_3",
      sender_kind: "bot",
      sender_id: "bot_main",
      sender_name: "Main",
      body: "| file | change |\n| --- | ---: |\n| tax.rs | <b>round</b> |",
      created_at_ms: 3,
      mentions: [],
      task_callback: null,
    });
    transport.emitEvent("bs://world-delta", {
      type: "flow_emitted",
      flow: {
        id: "flow_reply",
        timestamp_ms: 3,
        from_id: "bot_main",
        to_id: "proj:proj_acme:workspace",
        kind: "group_message",
        summary: "table",
      },
    });
    await vi.waitFor(() => {
      const reply = chat.shadowRoot?.querySelector('[data-msg-id="msg_3"]');
      expect(reply?.querySelector("table td")?.textContent).toBe("tax.rs");
    });
    const cell = chat.shadowRoot?.querySelectorAll('[data-msg-id="msg_3"] td')[1];
    expect(cell?.textContent).toBe("<b>round</b>");
    expect(cell?.querySelector("b")).toBeNull();
    expect(chat.messages.map((m) => m.msg_id)).toEqual(["msg_1", "msg_2", "msg_3"]);
    store.disconnect();
  });

  it("<bs-context-mounts-manager> starts from the stored mounts and keeps the repo path (review-3 U6)", async () => {
    transport.onInvoke("project_read_manifest", () => ({
      project_id: "proj_acme",
      repo_path: "/Users/dev/acme",
      manifest: {
        project_id: "proj_acme",
        name: "Acme Billing",
        context: [{ kind: "linear", team: "ACME", project: null, credential: "{{BS_SECRET:t}}", cache_mirror: false }],
      },
      project_toml_path: "/Users/dev/acme/.bot-swarm/project.toml",
      pending_config_trust: false,
    }));
    transport.onInvoke("project_save_manifest", () => ({
      project_id: "proj_acme",
      sha256: "x",
      project_toml_path: "/Users/dev/acme/.bot-swarm/project.toml",
      pending_config_trust: false,
    }));
    const mounts = new BsContextMountsManager();
    mounts.store = store;
    mounts.client = client;
    mounts.projectId = "proj_acme";
    document.body.appendChild(mounts);
    await vi.waitFor(() => {
      expect(mounts.mounts).toHaveLength(1);
    });
    expect(mounts.shadowRoot?.textContent).toContain("linear: ACME");
    expect(mounts.shadowRoot?.querySelector('[data-testid="project-repo-path"]')?.textContent).toContain(
      "/Users/dev/acme",
    );

    const pathInp = mounts.shadowRoot?.querySelector<HTMLInputElement>('[data-mount-field="path"]');
    if (!pathInp) throw new Error("missing path input");
    pathInp.value = "docs";
    pathInp.dispatchEvent(new Event("input"));
    mounts.shadowRoot?.querySelector<HTMLButtonElement>('[data-action="add-mount"]')?.click();
    mounts.shadowRoot?.querySelector<HTMLButtonElement>('[data-action="save-mounts"]')?.click();
    await vi.waitFor(() => {
      expect(transport.calls.some((c) => c.cmd === "project_save_manifest")).toBe(true);
    });
    const saved = transport.calls.find((c) => c.cmd === "project_save_manifest")?.args as {
      manifest: { name: string; context: Array<{ kind: string }> };
      repo_path: string | null;
    };
    expect(saved.repo_path).toBe("/Users/dev/acme");
    expect(saved.manifest.name).toBe("Acme Billing");
    expect(saved.manifest.context.map((m) => m.kind)).toEqual(["linear", "local_dir"]);
  });

  it("<bs-context-mounts-manager> refuses to save when the stored mounts cannot be read", async () => {
    transport.onInvoke("project_read_manifest", () => {
      throw new Error("database locked");
    });
    const mounts = new BsContextMountsManager();
    mounts.store = store;
    mounts.client = client;
    mounts.projectId = "proj_acme";
    document.body.appendChild(mounts);
    await vi.waitFor(() => {
      expect(mounts.shadowRoot?.querySelector('[data-testid="mounts-load-error"]')).toBeTruthy();
    });
    mounts.shadowRoot?.querySelector<HTMLButtonElement>('[data-action="save-mounts"]')?.click();
    await vi.waitFor(() => {
      expect(mounts.shadowRoot?.querySelector(".bs-error")?.textContent).toContain(
        "database locked",
      );
    });
    expect(transport.calls.some((c) => c.cmd === "project_save_manifest")).toBe(false);
  });

  it("renders headings, numbered lists and tables as text-only DOM", () => {
    const frag = renderSafeMarkdown(
      [
        "# Title <img src=x onerror=alert(1)>",
        "### Sub",
        "3. three",
        "4) four",
        "- bullet",
        "",
        "| a | b |",
        "|:--|:-:|",
        "| [x](javascript:alert(1)) | `c\\|d` |",
        "| only one |",
      ].join("\n"),
    );
    const host = document.createElement("div");
    host.appendChild(frag);
    expect(host.querySelector("h1")?.textContent).toBe("Title <img src=x onerror=alert(1)>");
    expect(host.querySelector("img")).toBeNull();
    expect(host.querySelector("h3")?.textContent).toBe("Sub");
    const ol = host.querySelector("ol");
    expect(ol?.getAttribute("start")).toBe("3");
    expect(ol?.querySelectorAll("li").length).toBe(2);
    expect(host.querySelector("ul li")?.textContent).toBe("bullet");
    const rows = host.querySelectorAll("table tbody tr");
    expect(rows.length).toBe(2);
    expect(host.querySelector("a")).toBeNull();
    expect(rows[0].querySelectorAll("td")[0].textContent).toBe("[x](javascript:alert(1))");
    expect(rows[0].querySelector("td code")?.textContent).toBe("c|d");
    expect(rows[1].querySelectorAll("td").length).toBe(2);
    expect(host.querySelector("th")?.style.textAlign).toBe("left");
    expect(host.querySelectorAll("th")[1].style.textAlign).toBe("center");
  });

  it("files a reply under the conversation it was sent from when the bot changes mid-send", async () => {
    let release: (v: unknown) => void = () => {};
    transport.onInvoke(
      "chat_send_message",
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.projectId = "proj_acme";
    chat.botId = "bot_main";
    document.body.appendChild(chat);
    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    if (!input) throw new Error("missing input");
    input.value = "Slow message";
    input.dispatchEvent(new Event("input"));
    const pending = chat.sendCurrentDraft();
    chat.botId = "bot_reviewer";
    release({ session_id: "sess_main_late", output_text: "", summary: "", final_state: "queued" });
    await pending;
    expect(chat.sessionId).toBeUndefined();
    chat.botId = "bot_main";
    expect(chat.sessionId).toBe("sess_main_late");
  });
});
