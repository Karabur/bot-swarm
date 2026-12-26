// The model indicator and selector of the chat composer.
import { fireEvent } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import type { BotModelOptions, ModelProvider, ReasoningEffort } from "../src/types.js";
import { mountChat, settle, type MountedChat } from "./chat-fixture.js";
import { createTestSdk, type TestSdk } from "./harness.js";

const ALL: ReasoningEffort[] = ["low", "medium", "high", "xhigh", "max"];

const PROVIDERS: ModelProvider[] = [
  {
    id: "claude",
    label: "Claude",
    installed: true,
    custom_models: true,
    models: [
      { id: "claude-opus-5-5", label: "Claude Opus 5.5", efforts: ALL },
      { id: "claude-sonnet-5-5", label: "Claude Sonnet 5.5", efforts: ALL },
      { id: "claude-fable-5-2", label: "Claude Fable 5.2", efforts: ALL },
      { id: "claude-haiku-5-5", label: "Claude Haiku 5.5", efforts: ALL },
    ],
  },
  {
    id: "codex",
    label: "Codex",
    installed: false,
    custom_models: true,
    models: [{ id: "gpt-6.2-sol", label: "GPT-6.2 Sol", efforts: ALL }],
  },
  {
    id: "agy",
    label: "Antigravity",
    installed: true,
    custom_models: true,
    models: [
      { id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["low", "medium", "high"] },
      { id: "gemini-pro-orchestrator", label: "Orchestrator (Carbon)", efforts: [] },
    ],
  },
];

function options(over: Partial<BotModelOptions> = {}): BotModelOptions {
  return {
    bot_id: "bot_main",
    project_id: "proj_acme",
    provider: "claude",
    model: "claude-fable-5-2",
    effort: "high",
    pending_config_trust: false,
    pending_reason: null,
    providers: PROVIDERS,
    ...over,
  };
}

const DM = { mode: "dm", botId: "bot_main", projectId: "proj_acme" } as const;

describe("<ChatPane> model indicator and selector", () => {
  let sdk: TestSdk;
  let chat: MountedChat;
  let hostState: BotModelOptions;

  beforeEach(() => {
    sdk = createTestSdk();
    hostState = options();
    sdk.transport.onInvoke("bot_model_options", () => hostState);
    sdk.transport.onInvoke("bot_set_model", (args) => {
      hostState = options({
        provider: String(args?.provider),
        model: (args?.model as string | null) ?? null,
        effort: (args?.effort as ReasoningEffort | null) ?? null,
      });
      return hostState;
    });
  });

  async function mount(): Promise<void> {
    chat = mountChat(sdk, DM);
    await settle();
  }

  const indicator = () =>
    chat.container.querySelector<HTMLButtonElement>('[data-action="open-model-menu"]');
  const menu = () => chat.container.querySelector<HTMLElement>('[data-testid="model-menu"]');
  const search = () => menu()!.querySelector<HTMLInputElement>('[data-field="model-search"]')!;
  const modelRows = () =>
    Array.from(menu()!.querySelectorAll<HTMLButtonElement>(".bs-model-list .bs-model-row"));
  const rowTexts = () =>
    modelRows().map((r) => r.querySelector(".bs-model-row-label")!.textContent);
  const effortBar = () => menu()!.querySelector<HTMLElement>(".bs-model-efforts");
  const effortRows = () =>
    Array.from(effortBar()?.querySelectorAll<HTMLButtonElement>(".bs-model-effort") ?? []);
  const note = () => menu()!.querySelector<HTMLElement>(".bs-model-note");
  const checked = (rows: HTMLButtonElement[]) =>
    rows
      .filter((r) => r.getAttribute("aria-pressed") === "true")
      .map((r) => (r.querySelector(".bs-model-row-label") ?? r).textContent);
  const setCalls = () => chat.callsOf("bot_set_model");
  const open = () => fireEvent.click(indicator()!);
  const type = (text: string) => fireEvent.change(search(), { target: { value: text } });
  const pick = async (target: HTMLElement): Promise<void> => {
    fireEvent.click(target);
    await settle();
  };
  const key = async (init: KeyboardEventInit): Promise<void> => {
    fireEvent.keyDown(search(), init);
    await settle();
  };

  it("hides the indicator when the host returns nothing, fails, or in group chat", async () => {
    sdk.transport.onInvoke("bot_model_options", () => undefined);
    await mount();
    expect(indicator()).toBeNull();

    chat.unmount();
    sdk.transport.onInvoke("bot_model_options", () => {
      throw new Error("bot not found");
    });
    await mount();
    expect(indicator()).toBeNull();

    chat.unmount();
    sdk.transport.onInvoke("bot_model_options", () => hostState);
    await mount();
    expect(indicator()).toBeTruthy();
    chat.setProps({ ...DM, mode: "group" });
    await settle();
    expect(indicator()).toBeNull();
  });

  it("saves model and effort changes, keeps compatible effort, and shows concrete defaults without Default options", async () => {
    hostState = options({ model: null, effort: null });
    await mount();
    // Unset model and effort resolve to the provider's concrete default model and effort.
    expect(indicator()!.textContent).toContain("Opus 5.5");
    expect(indicator()!.textContent).toContain("Med");
    expect(indicator()!.textContent).not.toContain("default");
    open();
    expect(document.activeElement).toBe(search());
    expect(note()).toBeNull();
    expect(rowTexts()).not.toContain("Claude default");
    expect(checked(modelRows())).toEqual(["Claude Opus 5.5"]);
    expect(effortRows().map((r) => r.dataset.effort)).toEqual(["low", "medium", "high", "xhigh", "max"]);
    expect(checked(effortRows())).toEqual(["Med"]);

    await pick(effortRows().find((r) => r.dataset.effort === "high")!);
    expect(setCalls()[0]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
      provider: "claude",
      model: "claude-opus-5-5",
      effort: "high",
    });

    await pick(modelRows().find((r) => r.dataset.modelId === "claude-fable-5-2")!);
    expect(setCalls()[1]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
      provider: "claude",
      model: "claude-fable-5-2",
      effort: "high",
    });
    // Popover stays open so the user can adjust effort next.
    expect(menu()).toBeTruthy();
    expect(checked(modelRows())).toEqual(["Claude Fable 5.2"]);

    await pick(effortRows().find((r) => r.dataset.effort === "max")!);
    expect(setCalls()[2]).toMatchObject({ model: "claude-fable-5-2", effort: "max" });
  });

  it("switches providers, falls back unsupported effort to default level, and disables uninstalled CLIs", async () => {
    hostState = options({ effort: "max" });
    await mount();
    open();

    // Uninstalled provider disables rows and shows a warning note.
    fireEvent.click(menu()!.querySelector<HTMLElement>('[data-model-provider="codex"]')!);
    expect(modelRows().every((r) => r.disabled)).toBe(true);
    expect(note()?.dataset.kind).toBe("warning");
    await pick(modelRows()[0]);
    await key({ key: "Enter" });
    await key({ key: "1", metaKey: true });
    expect(setCalls()).toEqual([]);

    // Installed provider without matching effort falls back to that model's default level (medium).
    fireEvent.click(menu()!.querySelector<HTMLElement>('[data-model-provider="agy"]')!);
    expect(effortBar()).toBeNull();
    await pick(modelRows().find((r) => r.dataset.modelId === "gemini-4-carbon")!);
    expect(setCalls()[0]).toMatchObject({ provider: "agy", model: "gemini-4-carbon", effort: "medium" });
    expect(effortRows().map((r) => r.dataset.effort)).toEqual(["low", "medium", "high"]);
    expect(checked(effortRows())).toEqual(["Med"]);

    // Model with no efforts hides the effort bar and clears effort.
    await pick(modelRows().find((r) => r.dataset.modelId === "gemini-pro-orchestrator")!);
    expect(setCalls()[1]).toMatchObject({ provider: "agy", model: "gemini-pro-orchestrator", effort: null });
    expect(effortBar()).toBeNull();

    // Switching back from a no-effort model picks the target model's default effort.
    await pick(modelRows().find((r) => r.dataset.modelId === "gemini-4-carbon")!);
    expect(setCalls()[2]).toMatchObject({ provider: "agy", model: "gemini-4-carbon", effort: "medium" });
  });

  it("filters models, allows custom typed models, and supports keyboard navigation and ⌘+digit", async () => {
    await mount();
    open();
    type("son");
    expect(rowTexts()).toEqual(["Claude Sonnet 5.5", "Use “son”"]);

    type("claude-haiku-5-5");
    expect(rowTexts()).toEqual(["Claude Haiku 5.5"]);

    type("claude-opus-6");
    await key({ key: "Enter" });
    expect(setCalls()[0]).toMatchObject({ provider: "claude", model: "claude-opus-6" });
    type("");
    expect(checked(modelRows())).toEqual(["claude-opus-6"]);

    fireEvent.keyDown(search(), { key: "ArrowDown" });
    expect(modelRows().findIndex((r) => r.dataset.active === "true")).toBe(1);
    fireEvent.keyDown(search(), { key: "ArrowUp" });
    fireEvent.keyDown(search(), { key: "ArrowUp" });
    expect(modelRows().findIndex((r) => r.dataset.active === "true")).toBe(modelRows().length - 1);

    await key({ key: "4", metaKey: true });
    expect(setCalls()[1]).toMatchObject({ model: "claude-haiku-5-5" });
  });

  it("refreshes options on open and closes on Escape, outside press, toggle, or Bot switch", async () => {
    await mount();
    hostState = options({ model: "claude-haiku-5-5", effort: null });
    open();
    await settle();
    expect(checked(modelRows())).toEqual(["Claude Haiku 5.5"]);

    fireEvent.keyDown(search(), { key: "Escape" });
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(indicator());

    open();
    fireEvent.pointerDown(search());
    expect(menu()).toBeTruthy();
    fireEvent.pointerDown(document.body);
    expect(menu()).toBeNull();

    open();
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    expect(menu()).toBeNull();
  });

  it("shows an error note and re-enables rows when the host refuses a model change", async () => {
    await mount();
    open();
    sdk.transport.onInvoke("bot_set_model", () => {
      throw new Error("This Bot's bot.toml waits for your approval.");
    });
    await pick(modelRows()[1]);
    expect(note()?.dataset.kind).toBe("error");
    expect(note()?.textContent).toContain("waits for your approval");
    expect(modelRows().some((r) => r.disabled)).toBe(false);
  });

  it("reloads model options when Core emits bs://models-updated", async () => {
    hostState = options({ model: null, effort: null });
    await mount();
    expect(indicator()!.textContent).toContain("Opus 5.5");

    hostState = options({
      model: null,
      effort: null,
      providers: [
        {
          ...PROVIDERS[0],
          models: [
            { id: "claude-opus-5-6", label: "Claude Opus 5.6", efforts: ALL },
            ...PROVIDERS[0].models,
          ],
        },
        ...PROVIDERS.slice(1),
      ],
    });
    sdk.transport.emitEvent("bs://models-updated", { providers: [], refreshed_at_ms: 1, refreshing: false });
    await settle();
    expect(indicator()!.textContent).toContain("Opus 5.6");
  });
});
