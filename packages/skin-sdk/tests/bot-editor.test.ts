import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  BsBotWorkspaceEditor,
  BsDrawerHost,
  SkinSdkClient,
  WorldStore,
  registerAllSkinSdkElements,
  setSkinIpcTransport,
} from "../src/index.js";
import { removeArrayOfTables, replaceTriggersInToml } from "../src/utils/toml.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

const TOML_WITH_TRIGGERS = `name = "Main"
harness = "claude"
allowed_secrets = ["GITHUB"]

[[triggers]]
kind = "timer"
cron = "0 9 * * 1-5"
action = { session_prompt = "Morning summary" }

[[triggers]]
kind = "environment"
event = "screen.unlocked"
[triggers.action]
session_prompt = """
[not a header]
"""

[sandbox]
net = true
`;

const MANIFEST_TRIGGERS = [
  {
    kind: "timer",
    id: null,
    cron: "0 9 * * 1-5",
    tz: null,
    interval_sec: null,
    catch_up: "skip",
    action: { session_prompt: "Morning summary" },
  },
  {
    kind: "environment",
    id: null,
    event: "screen.unlocked",
    cooldown_sec: null,
    action: { session_prompt: "\n[not a header]\n" },
  },
];

describe("bot.toml trigger serialization (review-3 U12)", () => {
  it("removes [[triggers]] with sub-tables and keeps other tables", () => {
    const rest = removeArrayOfTables(TOML_WITH_TRIGGERS, "triggers");
    expect(rest).not.toContain("[[triggers]]");
    expect(rest).not.toContain("[triggers.action]");
    expect(rest).not.toContain("not a header");
    expect(rest).toContain('allowed_secrets = ["GITHUB"]');
    expect(rest).toContain("[sandbox]\nnet = true");
  });

  it("re-serializes the list, dropping nulls", () => {
    const out = replaceTriggersInToml(TOML_WITH_TRIGGERS, [MANIFEST_TRIGGERS[1]]);
    expect(out.match(/\[\[triggers\]\]/g)?.length).toBe(1);
    expect(out).toContain('kind = "environment"\nevent = "screen.unlocked"');
    expect(out).toContain('action = { session_prompt = "\\n[not a header]\\n" }');
    expect(out).not.toContain("cooldown_sec");
    expect(out).not.toContain("0 9 * * 1-5");
    expect(out).toContain("[sandbox]");
    expect(replaceTriggersInToml(TOML_WITH_TRIGGERS, [])).not.toContain("triggers");
  });
});

describe("<bs-bot-workspace-editor> (review-3 U12)", () => {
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
    transport.onInvoke("bot_read_workspace", (args) => ({
      bot_id: String(args?.bot_id),
      project_id: "proj_acme",
      workspace_path: "/tmp/bot",
      soul_md: `# Soul of ${String(args?.bot_id)}`,
      agents_md: "# Agents",
      bot_toml: TOML_WITH_TRIGGERS,
      manifest: {
        name: "Main",
        harness: "claude",
        max_concurrent_sessions: 1,
        triggers: MANIFEST_TRIGGERS,
        allowed_secrets: ["GITHUB"],
      },
      recent_memories: [],
    }));
    transport.onInvoke("bot_save_workspace", (args) => ({
      bot_id: String(args?.bot_id),
      sha256: "abc",
      workspace_path: "/tmp/bot",
      pending_config_trust: false,
    }));
  });

  async function mountEditor(botId: string): Promise<BsBotWorkspaceEditor> {
    const editor = new BsBotWorkspaceEditor();
    editor.store = store;
    editor.client = client;
    editor.botId = botId;
    document.body.appendChild(editor);
    await vi.waitFor(() => {
      expect(
        editor.shadowRoot?.querySelector<HTMLTextAreaElement>('[data-editor-tab="soul"]')?.value,
      ).toBe(`# Soul of ${botId}`);
    });
    return editor;
  }

  function q<T extends Element>(editor: HTMLElement, sel: string): T | null {
    return editor.shadowRoot?.querySelector<T>(sel) ?? null;
  }

  it("Remove takes the trigger out of the saved bot.toml", async () => {
    const editor = await mountEditor("bot_main");
    q<HTMLButtonElement>(editor, '[data-tab="triggers"]')?.click();
    q<HTMLButtonElement>(editor, '[data-remove-trigger="0"]')?.click();
    expect(editor.isDirty).toBe(true);

    q<HTMLButtonElement>(editor, '[data-tab="toml"]')?.click();
    const shown = q<HTMLTextAreaElement>(editor, '[data-editor-tab="toml"]')?.value ?? "";
    expect(shown).not.toContain("0 9 * * 1-5");

    await editor.saveWorkspace();
    const save = transport.calls.find((c) => c.cmd === "bot_save_workspace");
    const toml = String(save?.args?.bot_toml);
    expect(toml.match(/\[\[triggers\]\]/g)?.length).toBe(1);
    expect(toml).not.toContain("0 9 * * 1-5");
    expect(toml).toContain('event = "screen.unlocked"');
    expect(toml).toContain("[sandbox]");
    expect(editor.isDirty).toBe(false);
  });

  it("locks the trigger list after a hand edit of bot.toml", async () => {
    const editor = await mountEditor("bot_main");
    q<HTMLButtonElement>(editor, '[data-tab="toml"]')?.click();
    const ta = q<HTMLTextAreaElement>(editor, '[data-editor-tab="toml"]');
    if (!ta) throw new Error("no toml editor");
    ta.value = `${ta.value}\n# note\n`;
    ta.dispatchEvent(new Event("input"));
    q<HTMLButtonElement>(editor, '[data-tab="triggers"]')?.click();
    expect(q(editor, '[data-testid="triggers-locked"]')).toBeTruthy();
    expect(q<HTMLButtonElement>(editor, '[data-remove-trigger="0"]')?.disabled).toBe(true);
  });

  it("asks before a Bot switch drops unsaved edits", async () => {
    const editor = await mountEditor("bot_main");
    const soul = q<HTMLTextAreaElement>(editor, '[data-editor-tab="soul"]');
    if (!soul) throw new Error("no soul editor");
    soul.value = "# Edited";
    soul.dispatchEvent(new Event("input"));

    const reads = transport.calls.filter((c) => c.cmd === "bot_read_workspace").length;
    editor.botId = "bot_reviewer";
    expect(editor.botId).toBe("bot_main");
    expect(q(editor, '[data-testid="dirty-guard"]')).toBeTruthy();
    expect(transport.calls.filter((c) => c.cmd === "bot_read_workspace").length).toBe(reads);

    q<HTMLButtonElement>(editor, '[data-action="guard-keep"]')?.click();
    expect(q(editor, '[data-testid="dirty-guard"]')).toBeNull();
    expect(q<HTMLTextAreaElement>(editor, '[data-editor-tab="soul"]')?.value).toBe("# Edited");

    editor.botId = "bot_reviewer";
    q<HTMLButtonElement>(editor, '[data-action="guard-save"]')?.click();
    await vi.waitFor(() => {
      expect(editor.botId).toBe("bot_reviewer");
    });
    const save = transport.calls.find((c) => c.cmd === "bot_save_workspace");
    expect(save?.args?.bot_id).toBe("bot_main");
    expect(save?.args?.soul_md).toBe("# Edited");
    await vi.waitFor(() => {
      expect(q<HTMLTextAreaElement>(editor, '[data-editor-tab="soul"]')?.value).toBe(
        "# Soul of bot_reviewer",
      );
    });
  });

  it("the drawer asks before closing an editor with unsaved edits", async () => {
    const host = new BsDrawerHost();
    host.store = store;
    host.client = client;
    document.body.appendChild(host);
    const editor = host.openBotEditor("bot_main");
    await vi.waitFor(() => {
      expect(q<HTMLTextAreaElement>(editor, '[data-editor-tab="soul"]')?.value).toBe(
        "# Soul of bot_main",
      );
    });
    const soul = q<HTMLTextAreaElement>(editor, '[data-editor-tab="soul"]');
    if (!soul) throw new Error("no soul editor");
    soul.value = "# Edited";
    soul.dispatchEvent(new Event("input"));

    host.close();
    expect(host.state.open).toBe(true);
    expect(host.shadowRoot?.querySelector('[data-testid="drawer-unsaved-guard"]')).toBeTruthy();
    // The editor was not re-mounted (no reload wiped the edit).
    expect(q<HTMLTextAreaElement>(editor, '[data-editor-tab="soul"]')?.value).toBe("# Edited");

    host.shadowRoot?.querySelector<HTMLButtonElement>('[data-action="discard-unsaved"]')?.click();
    expect(host.state.open).toBe(false);
  });
});

describe("config save notice (review-3 U13)", () => {
  it("says why a save waits for approval", async () => {
    registerAllSkinSdkElements();
    const transport = new MockIpcTransport();
    const client = new SkinSdkClient(transport);
    const store = new WorldStore(client);
    transport.onInvoke("bot_read_workspace", () => ({
      bot_id: "bot_main",
      soul_md: "",
      agents_md: "",
      bot_toml: 'name = "Main"\n',
      recent_memories: [],
    }));
    transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "abc",
      workspace_path: "/tmp/bot",
      pending_config_trust: true,
      pending_reason: "A third-party skin ran in the main window during this session.",
    }));
    const editor = new BsBotWorkspaceEditor();
    editor.store = store;
    editor.client = client;
    editor.botId = "bot_main";
    document.body.appendChild(editor);
    await vi.waitFor(() => {
      expect(transport.calls.some((c) => c.cmd === "bot_read_workspace")).toBe(true);
    });
    await editor.saveWorkspace();
    expect(editor.shadowRoot?.textContent).toContain("approval window");
    expect(editor.shadowRoot?.textContent).toContain("A third-party skin ran");
  });
});
