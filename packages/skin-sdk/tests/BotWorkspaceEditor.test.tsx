import { fireEvent, waitFor, type RenderResult } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  BotWorkspaceEditor,
  type BotWorkspaceEditorProps,
} from "../src/components/bot-editor/BotWorkspaceEditor.js";
import type { BotSaveResult } from "../src/ipc.js";
import type { BotWorkspaceFiles } from "../src/types.js";
import { MANIFEST_TRIGGERS, TOML_WITH_TRIGGERS } from "./bot-toml-fixture.js";
import {
  callsOf,
  createTestSdk,
  hostResult,
  need,
  renderWithSdk,
  type TestSdk,
} from "./harness.js";

function workspaceSdk(): TestSdk {
  const sdk = createTestSdk();
  sdk.transport.onInvoke("bot_read_workspace", (args) => ({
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
  sdk.transport.onInvoke("bot_save_workspace", (args) => ({
    bot_id: String(args?.bot_id),
    sha256: "abc",
    workspace_path: "/tmp/bot",
    pending_config_trust: false,
  }));
  return sdk;
}

const click = (root: ParentNode, selector: string) => fireEvent.click(need(root, selector));
const openTab = (root: ParentNode, tab: string) => click(root, `[data-tab="${tab}"]`);
const fileArea = (root: ParentNode, tab: string) =>
  need<HTMLTextAreaElement>(root, `[data-editor-tab="${tab}"]`);
const typeInFile = (root: ParentNode, tab: string, value: string) =>
  fireEvent.change(fileArea(root, tab), { target: { value } });

async function mountEditor(sdk: TestSdk, props: BotWorkspaceEditorProps): Promise<RenderResult> {
  const view = renderWithSdk(<BotWorkspaceEditor {...props} />, sdk);
  await waitFor(() => {
    expect(view.container.querySelector<HTMLTextAreaElement>('[data-editor-tab="soul"]')?.value).toBe(
      `# Soul of ${props.botId}`,
    );
  });
  return view;
}

describe("<BotWorkspaceEditor>", () => {
  it("loads host workspace, edits files, adds triggers, displays memories, and saves", async () => {
    const sdk = createTestSdk();
    const ws = hostResult<BotWorkspaceFiles>("bot_read_workspace");
    const saved = hostResult<BotSaveResult>("bot_save_workspace");
    sdk.transport.onInvoke("bot_read_workspace", () => ws);
    sdk.transport.onInvoke("bot_save_workspace", () => saved);
    const { container } = renderWithSdk(<BotWorkspaceEditor botId={ws.bot_id} />, sdk);

    await waitFor(() => expect(fileArea(container, "soul").value).toBe(ws.soul_md));
    typeInFile(container, "soul", "# Updated Soul");

    openTab(container, "triggers");
    click(container, '[data-action="add-trigger"]');
    click(container, '[data-action="save-workspace"]');

    await waitFor(() => expect(callsOf(sdk, "bot_save_workspace")).toHaveLength(1));
    const sent = callsOf(sdk, "bot_save_workspace")[0];
    expect(sent?.soul_md).toBe("# Updated Soul");
    expect(String(sent?.bot_toml)).toContain("[[triggers]]");
    expect(sent?.project_id).toBe(ws.project_id);
    await waitFor(() => expect(container.textContent).toContain(saved.sha256.slice(0, 12)));

    openTab(container, "memory");
    expect(container.textContent).toContain(ws.recent_memories[0].file_name);
  });

  it("reports pending approval reason when Core holds a save for trust", async () => {
    const sdk = workspaceSdk();
    sdk.transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "abc",
      workspace_path: "/tmp/bot",
      pending_config_trust: true,
      pending_reason: "A third-party skin ran in the main window during this session.",
    }));
    const { container } = await mountEditor(sdk, { botId: "bot_main" });

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => expect(container.textContent).toContain("waits for your approval"));
    expect(container.textContent).toContain("A third-party skin ran");
  });

  it("removes a trigger from bot.toml, adds an integration trigger, and tracks dirty state", async () => {
    const sdk = workspaceSdk();
    const onDirtyChange = vi.fn();
    const { container } = await mountEditor(sdk, { botId: "bot_main", onDirtyChange });
    expect(onDirtyChange).not.toHaveBeenCalled();

    openTab(container, "triggers");
    click(container, '[data-remove-trigger="0"]');
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);

    // Switch kind to integration and preserve draft across tab switch.
    const field = (name: string) => need<HTMLInputElement>(container, `[data-field="${name}"]`);
    fireEvent.change(field("trigger-prompt"), { target: { value: "Review the merge" } });
    fireEvent.change(field("trigger-kind"), { target: { value: "integration" } });
    openTab(container, "soul");
    openTab(container, "triggers");
    expect(field("trigger-kind").value).toBe("integration");
    click(container, '[data-action="add-trigger"]');

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
    const toml = String(callsOf(sdk, "bot_save_workspace")[0]?.bot_toml);
    expect(toml).not.toContain("0 9 * * 1-5");
    expect(toml).toContain('connector = "github"\nevent = "pull_request.merged"');
    expect(toml).toContain("[sandbox]");
  });

  it("locks the trigger list after a hand edit of bot.toml until a save reloads it", async () => {
    const sdk = workspaceSdk();
    const { container } = await mountEditor(sdk, { botId: "bot_main" });
    openTab(container, "toml");
    typeInFile(container, "toml", `${fileArea(container, "toml").value}\n# note\n`);

    openTab(container, "triggers");
    expect(container.querySelector('[data-testid="triggers-locked"]')).toBeTruthy();
    expect(need<HTMLButtonElement>(container, '[data-action="add-trigger"]').disabled).toBe(true);

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => expect(callsOf(sdk, "bot_read_workspace")).toHaveLength(2));
    await waitFor(() => expect(container.querySelector('[data-testid="triggers-locked"]')).toBeNull());
    expect(String(callsOf(sdk, "bot_save_workspace")[0]?.bot_toml)).toContain("# note");
  });

  it("guards unsaved edits on Bot switch (Keep, Save, Discard) and switches cleanly when clean", async () => {
    const sdk = workspaceSdk();
    const onDirtyChange = vi.fn();
    const view = await mountEditor(sdk, { botId: "bot_main", onDirtyChange });
    const { container } = view;

    // Clean switch loads immediately without guard.
    view.rerender(<BotWorkspaceEditor botId="bot_reviewer" onDirtyChange={onDirtyChange} />);
    expect(container.querySelector('[data-testid="dirty-guard"]')).toBeNull();
    await waitFor(() => expect(fileArea(container, "soul").value).toBe("# Soul of bot_reviewer"));

    // Dirty switch asks first: Keep editing preserves edits.
    typeInFile(container, "soul", "# Edited");
    view.rerender(<BotWorkspaceEditor botId="bot_main" onDirtyChange={onDirtyChange} />);
    expect(container.querySelector('[data-testid="dirty-guard"]')).toBeTruthy();
    click(container, '[data-action="guard-keep"]');
    expect(container.querySelector('[data-testid="dirty-guard"]')).toBeNull();
    expect(fileArea(container, "soul").value).toBe("# Edited");

    // Save switches after saving.
    view.rerender(<BotWorkspaceEditor botId="bot_reviewer" onDirtyChange={onDirtyChange} />);
    view.rerender(<BotWorkspaceEditor botId="bot_main" onDirtyChange={onDirtyChange} />);
    click(container, '[data-action="guard-save"]');
    await waitFor(() => expect(fileArea(container, "soul").value).toBe("# Soul of bot_main"));
    expect(callsOf(sdk, "bot_save_workspace")[0]?.bot_id).toBe("bot_reviewer");

    // Discard switches without saving.
    typeInFile(container, "soul", "# Dropped");
    view.rerender(<BotWorkspaceEditor botId="bot_reviewer" onDirtyChange={onDirtyChange} />);
    click(container, '[data-action="guard-discard"]');
    await waitFor(() => expect(fileArea(container, "soul").value).toBe("# Soul of bot_reviewer"));
    expect(callsOf(sdk, "bot_save_workspace")).toHaveLength(1);
  });

  it("reports load and save errors and only fires onSaved on success", async () => {
    const sdk = workspaceSdk();
    let failSave = true;
    sdk.transport.onInvoke("bot_save_workspace", (args) => {
      if (failSave) throw new Error("disk full");
      return { bot_id: String(args?.bot_id), sha256: "", workspace_path: "/tmp/bot", pending_config_trust: false };
    });
    const onSaved = vi.fn();
    const { container, unmount } = await mountEditor(sdk, { botId: "bot_main", onSaved });

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => expect(container.textContent).toContain("disk full"));
    expect(onSaved).not.toHaveBeenCalled();

    failSave = false;
    click(container, '[data-action="save-workspace"]');
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith("bot_main"));
    unmount();

    sdk.transport.onInvoke("bot_read_workspace", () => {
      throw new Error("workspace missing");
    });
    const failed = renderWithSdk(<BotWorkspaceEditor botId="bot_main" />, sdk);
    await waitFor(() => expect(failed.container.textContent).toContain("workspace missing"));
  });
});
