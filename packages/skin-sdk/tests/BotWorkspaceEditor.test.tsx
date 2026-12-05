import { fireEvent, waitFor, type RenderResult } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  BotWorkspaceEditor,
  type BotWorkspaceEditorProps,
} from "../src/components/bot-editor/BotWorkspaceEditor.js";
import { MANIFEST_TRIGGERS, TOML_WITH_TRIGGERS } from "./bot-toml-fixture.js";
import type { BotSaveResult } from "../src/ipc.js";
import type { BotWorkspaceFiles } from "../src/types.js";
import {
  callsOf,
  createTestSdk,
  hostResult,
  need,
  renderWithSdk,
  type TestSdk,
} from "./harness.js";

/** A test SDK whose host has a workspace with two triggers for every Bot, and takes each save. */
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

function click(root: ParentNode, selector: string): void {
  fireEvent.click(need(root, selector));
}

function openTab(root: ParentNode, tab: string): void {
  click(root, `[data-tab="${tab}"]`);
}

/** The text area of an open file tab (`soul`, `agents` or `toml`). */
function fileArea(root: ParentNode, tab: string): HTMLTextAreaElement {
  return need<HTMLTextAreaElement>(root, `[data-editor-tab="${tab}"]`);
}

function typeInFile(root: ParentNode, tab: string, value: string): void {
  fireEvent.change(fileArea(root, tab), { target: { value } });
}

/** Renders the editor and waits for the workspace of `workspaceSdk()` to load. */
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
  it("tells the user when a save waits for Core approval", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("bot_read_workspace", () => ({
      bot_id: "bot_main",
      soul_md: "# Soul",
      agents_md: "# Agents",
      bot_toml: 'name = "Main"\nharness = "claude"\n',
      recent_memories: [],
    }));
    sdk.transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "abc",
      workspace_path: "/tmp/bot_main",
      pending_config_trust: true,
    }));
    const { container } = renderWithSdk(<BotWorkspaceEditor botId="bot_main" />, sdk);
    await waitFor(() => {
      expect(container.querySelector('[data-editor-tab="soul"]')).toBeTruthy();
    });

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(container.textContent).toContain(
        "Confirm this change in the Bot Swarm approval window",
      );
    });
  });

  it("says why a save waits for approval (review-3 U13)", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("bot_read_workspace", () => ({
      bot_id: "bot_main",
      soul_md: "",
      agents_md: "",
      bot_toml: 'name = "Main"\n',
      recent_memories: [],
    }));
    sdk.transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "abc",
      workspace_path: "/tmp/bot",
      pending_config_trust: true,
      pending_reason: "A third-party skin ran in the main window during this session.",
    }));
    const { container } = renderWithSdk(<BotWorkspaceEditor botId="bot_main" />, sdk);
    await waitFor(() => {
      expect(container.querySelector('[data-editor-tab="soul"]')).toBeTruthy();
    });

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(container.textContent).toContain("approval window");
    });
    expect(container.textContent).toContain("A third-party skin ran");
  });

  it("loads and saves the workspace and supports adding [[triggers]]", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("bot_read_workspace", () => ({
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
    sdk.transport.onInvoke("bot_save_workspace", () => ({
      bot_id: "bot_main",
      sha256: "1234567890abcdef",
      workspace_path: "/tmp/bot_main",
      pending_config_trust: false,
    }));
    const view = renderWithSdk(<BotWorkspaceEditor botId="bot_main" />, sdk);
    const { container } = view;
    expect(container.textContent).toContain("Loading workspace...");
    expect(view.getByRole("heading").textContent).toBe("Bot Workspace · bot_main");

    await waitFor(() => {
      expect(container.querySelector<HTMLTextAreaElement>('[data-editor-tab="soul"]')?.value).toBe(
        "# Soul",
      );
    });
    expect(need(container, '[data-tab="soul"]').getAttribute("data-active")).toBe("true");
    expect(need(container, '[data-tab="memory"]').textContent).toBe("memory/ (1)");
    typeInFile(container, "soul", "# Updated Soul");

    openTab(container, "agents");
    expect(fileArea(container, "agents").value).toBe("# Agents");

    openTab(container, "triggers");
    expect(need(container, '[data-tab="triggers"]').getAttribute("data-active")).toBe("true");
    expect(need(container, '[data-tab="soul"]').getAttribute("data-active")).toBe("false");
    click(container, '[data-action="add-trigger"]');
    expect(need(container, '[data-tab="triggers"]').textContent).toBe("Triggers (1)");
    expect(container.textContent).toContain("timer · 0 9 * * 1-5");

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(callsOf(sdk, "bot_save_workspace")).toHaveLength(1);
    });
    const saved = callsOf(sdk, "bot_save_workspace")[0];
    expect(saved?.bot_id).toBe("bot_main");
    expect(saved?.soul_md).toBe("# Updated Soul");
    expect(saved?.agents_md).toBe("# Agents");
    expect(String(saved?.bot_toml)).toContain("[[triggers]]");
    expect(String(saved?.bot_toml)).toContain('action = { session_prompt = "Run scheduled check." }');
    expect(saved?.project_id).toBe("proj_acme");
    await waitFor(() => {
      expect(container.textContent).toContain("Saved & trusted (1234567890ab)");
    });

    openTab(container, "memory");
    expect(container.textContent).toContain("notes.md");
    expect(container.textContent).toContain("Remember tax rules");
  });

  it("Remove takes the trigger out of the saved bot.toml (review-3 U12)", async () => {
    const sdk = workspaceSdk();
    const onDirtyChange = vi.fn();
    const { container } = await mountEditor(sdk, { botId: "bot_main", onDirtyChange });
    openTab(container, "triggers");
    expect(container.textContent).toContain("environment · screen.unlocked");
    click(container, '[data-remove-trigger="0"]');
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);

    openTab(container, "toml");
    expect(fileArea(container, "toml").value).not.toContain("0 9 * * 1-5");

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(onDirtyChange).toHaveBeenLastCalledWith(false);
    });
    const toml = String(callsOf(sdk, "bot_save_workspace")[0]?.bot_toml);
    expect(toml.match(/\[\[triggers\]\]/g)?.length).toBe(1);
    expect(toml).not.toContain("0 9 * * 1-5");
    expect(toml).toContain('event = "screen.unlocked"');
    expect(toml).toContain("[sandbox]");
  });

  it("locks the trigger list after a hand edit of bot.toml, until a save reads it again", async () => {
    const sdk = workspaceSdk();
    const { container } = await mountEditor(sdk, { botId: "bot_main" });
    openTab(container, "toml");
    typeInFile(container, "toml", `${fileArea(container, "toml").value}\n# note\n`);

    openTab(container, "triggers");
    expect(container.querySelector('[data-testid="triggers-locked"]')).toBeTruthy();
    expect(need<HTMLButtonElement>(container, '[data-remove-trigger="0"]').disabled).toBe(true);
    expect(need<HTMLButtonElement>(container, '[data-action="add-trigger"]').disabled).toBe(true);

    // The host parses the saved file, and the editor reads the workspace again.
    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(callsOf(sdk, "bot_read_workspace")).toHaveLength(2);
    });
    await waitFor(() => {
      expect(container.querySelector('[data-testid="triggers-locked"]')).toBeNull();
    });
    expect(String(callsOf(sdk, "bot_save_workspace")[0]?.bot_toml)).toContain("# note");
    expect(need<HTMLButtonElement>(container, '[data-remove-trigger="0"]').disabled).toBe(false);
    expect(container.textContent).toContain("Saved & trusted (abc)");
  });

  it("asks before a Bot switch drops unsaved edits (review-3 U12)", async () => {
    const sdk = workspaceSdk();
    const view = await mountEditor(sdk, { botId: "bot_main" });
    const { container } = view;
    typeInFile(container, "soul", "# Edited");

    const reads = callsOf(sdk, "bot_read_workspace").length;
    view.rerender(<BotWorkspaceEditor {...{ botId: "bot_reviewer" }} />);
    expect(view.getByRole("heading").textContent).toBe("Bot Workspace · bot_main");
    const guard = need(container, '[data-testid="dirty-guard"]');
    expect(guard.getAttribute("role")).toBe("alertdialog");
    expect(guard.textContent).toContain(
      "Unsaved changes to bot_main. Save them before opening bot_reviewer?",
    );
    expect(callsOf(sdk, "bot_read_workspace").length).toBe(reads);

    click(container, '[data-action="guard-keep"]');
    expect(container.querySelector('[data-testid="dirty-guard"]')).toBeNull();
    expect(fileArea(container, "soul").value).toBe("# Edited");

    // The parent goes back to the Bot in the editor, then asks for the other Bot again.
    view.rerender(<BotWorkspaceEditor {...{ botId: "bot_main" }} />);
    expect(container.querySelector('[data-testid="dirty-guard"]')).toBeNull();
    view.rerender(<BotWorkspaceEditor {...{ botId: "bot_reviewer" }} />);
    click(container, '[data-action="guard-save"]');
    await waitFor(() => {
      expect(view.getByRole("heading").textContent).toBe("Bot Workspace · bot_reviewer");
    });
    const saved = callsOf(sdk, "bot_save_workspace")[0];
    expect(saved?.bot_id).toBe("bot_main");
    expect(saved?.soul_md).toBe("# Edited");
    await waitFor(() => {
      expect(fileArea(container, "soul").value).toBe("# Soul of bot_reviewer");
    });
    expect(container.querySelector('[data-testid="dirty-guard"]')).toBeNull();
  });

  it("Discard opens the other Bot without a save", async () => {
    const sdk = workspaceSdk();
    const onDirtyChange = vi.fn();
    const view = await mountEditor(sdk, { botId: "bot_main", onDirtyChange });
    const { container } = view;
    typeInFile(container, "soul", "# Edited");

    view.rerender(<BotWorkspaceEditor {...{ botId: "bot_reviewer", onDirtyChange }} />);
    click(container, '[data-action="guard-discard"]');
    expect(onDirtyChange).toHaveBeenLastCalledWith(false);
    await waitFor(() => {
      expect(fileArea(container, "soul").value).toBe("# Soul of bot_reviewer");
    });
    expect(callsOf(sdk, "bot_save_workspace")).toHaveLength(0);
  });

  it("switches at once to another Bot when there are no unsaved edits", async () => {
    const sdk = workspaceSdk();
    const view = await mountEditor(sdk, { botId: "bot_main" });
    view.rerender(<BotWorkspaceEditor {...{ botId: "bot_reviewer" }} />);
    expect(view.container.querySelector('[data-testid="dirty-guard"]')).toBeNull();
    expect(view.container.textContent).toContain("Loading workspace...");
    await waitFor(() => {
      expect(fileArea(view.container, "soul").value).toBe("# Soul of bot_reviewer");
    });
  });

  it("onDirtyChange reports true after an edit and false after a save", async () => {
    const sdk = workspaceSdk();
    const onDirtyChange = vi.fn();
    const { container } = await mountEditor(sdk, { botId: "bot_main", onDirtyChange });
    expect(onDirtyChange).not.toHaveBeenCalled();

    typeInFile(container, "soul", "# Edited");
    typeInFile(container, "soul", "# Edited again");
    expect(onDirtyChange.mock.calls).toEqual([[true]]);

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(onDirtyChange.mock.calls).toEqual([[true], [false]]);
    });
    // The save did not load the workspace again, so the edit is still in the editor.
    expect(fileArea(container, "soul").value).toBe("# Edited again");
  });

  it("calls onSaved with the Bot after a save, and not after a failed save", async () => {
    const sdk = workspaceSdk();
    let fail = true;
    sdk.transport.onInvoke("bot_save_workspace", (args) => {
      if (fail) throw new Error("disk full");
      return {
        bot_id: String(args?.bot_id),
        sha256: "",
        workspace_path: "/tmp/bot",
        pending_config_trust: false,
      };
    });
    const onSaved = vi.fn();
    const onDirtyChange = vi.fn();
    const { container } = await mountEditor(sdk, { botId: "bot_main", onSaved, onDirtyChange });
    typeInFile(container, "soul", "# Edited");

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(container.textContent).toContain("disk full");
    });
    expect(onSaved).not.toHaveBeenCalled();
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);

    fail = false;
    click(container, '[data-action="save-workspace"]');
    await waitFor(() => {
      expect(onSaved).toHaveBeenCalledTimes(1);
    });
    expect(onSaved).toHaveBeenCalledWith("bot_main");
    expect(container.textContent).toContain("Workspace saved.");
    expect(container.textContent).not.toContain("disk full");
  });

  it("adds an integration trigger from the first values of its kind", async () => {
    const sdk = workspaceSdk();
    const { container } = await mountEditor(sdk, { botId: "bot_main" });
    openTab(container, "triggers");
    const field = (name: string): HTMLInputElement =>
      need<HTMLInputElement>(container, `[data-field="${name}"]`);

    fireEvent.change(field("trigger-prompt"), { target: { value: "Review the merge" } });
    fireEvent.change(field("trigger-kind"), { target: { value: "environment" } });
    expect(field("trigger-primary").value).toBe("screen.unlocked");
    fireEvent.change(field("trigger-kind"), { target: { value: "integration" } });
    expect(field("trigger-primary").value).toBe("github");
    expect(field("trigger-secondary").value).toBe("pull_request.merged");
    expect(field("trigger-prompt").value).toBe("Review the merge");

    // The values of the form stay when the tab closes.
    openTab(container, "soul");
    openTab(container, "triggers");
    expect(field("trigger-kind").value).toBe("integration");

    click(container, '[data-action="add-trigger"]');
    expect(container.textContent).toContain("integration · github:pull_request.merged");
    openTab(container, "toml");
    const toml = fileArea(container, "toml").value;
    expect(toml.match(/\[\[triggers\]\]/g)?.length).toBe(3);
    expect(toml).toContain('connector = "github"\nevent = "pull_request.merged"');
    expect(toml).toContain('action = { session_prompt = "Review the merge" }');
  });

  it("shows why the workspace could not be read", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("bot_read_workspace", () => {
      throw new Error("workspace missing");
    });
    const { container } = renderWithSdk(<BotWorkspaceEditor botId="bot_main" />, sdk);
    await waitFor(() => {
      expect(container.textContent).toContain("workspace missing");
    });
    expect(container.textContent).not.toContain("Loading workspace...");
  });

  it("loads and saves with the shapes of the real host", async () => {
    const sdk = createTestSdk();
    const ws = hostResult<BotWorkspaceFiles>("bot_read_workspace");
    const saved = hostResult<BotSaveResult>("bot_save_workspace");
    sdk.transport.onInvoke("bot_read_workspace", () => ws);
    sdk.transport.onInvoke("bot_save_workspace", () => saved);
    const { container } = renderWithSdk(<BotWorkspaceEditor botId={ws.bot_id} />, sdk);
    await waitFor(() => expect(fileArea(container, "soul").value).toBe(ws.soul_md));

    openTab(container, "memory");
    expect(container.textContent).toContain(ws.recent_memories[0].file_name);

    click(container, '[data-action="save-workspace"]');
    await waitFor(() => expect(container.textContent).toContain(saved.sha256.slice(0, 12)));
    const args = callsOf(sdk, "bot_save_workspace")[0];
    expect(args?.bot_toml).toBe(ws.bot_toml);
    expect(args?.project_id).toBe(ws.project_id);
  });
});
