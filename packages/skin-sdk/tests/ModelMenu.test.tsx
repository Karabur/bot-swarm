// The model indicator and selector of the chat composer.
import { act, fireEvent } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import {
  effortLabel,
  effortName,
  modelIndicatorParts,
  type ModelPick,
} from "../src/components/chat/model-options.js";
import type { BotModelOptions, ModelProvider, ReasoningEffort } from "../src/types.js";
import { mountChat, settle, type MountedChat } from "./chat-fixture.js";
import { createTestSdk, type TestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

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

describe("model texts", () => {
  it("names the reasoning levels, short and in full", () => {
    expect(ALL.map(effortLabel)).toEqual(["Low", "Med", "High", "XHigh", "Max"]);
    expect(ALL.map(effortName)).toEqual(["Low", "Medium", "High", "Extra high", "Max"]);
  });

  it("gives the indicator its texts", () => {
    expect(modelIndicatorParts(options())).toEqual({
      providerId: "claude",
      model: "Fable 5.2",
      effort: "High",
      title: "Model: Claude Fable 5.2, effort high. Click to change.",
    });
    expect(modelIndicatorParts(options({ model: null, effort: null }))).toMatchObject({
      model: "Claude default",
      effort: null,
      title: "Model: Claude default. Click to change.",
    });
    const pick: ModelPick = { provider: "claude", model: null, effort: null };
    expect(pick.model).toBeNull();
  });
});

describe("<ChatPane> model indicator and selector", () => {
  let sdk: TestSdk;
  let chat: MountedChat;
  /** What the mock host holds for the Bot. */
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
  const effortBar = () => menu()!.querySelector<HTMLElement>(".bs-model-efforts")!;
  const effortRows = () =>
    Array.from(effortBar().querySelectorAll<HTMLButtonElement>(".bs-model-effort"));
  const note = () => menu()!.querySelector<HTMLElement>(".bs-model-note")!;
  const checked = (rows: HTMLButtonElement[]) =>
    rows
      .filter((r) => r.getAttribute("aria-pressed") === "true")
      .map((r) => (r.querySelector(".bs-model-row-label") ?? r).textContent);
  const setCalls = () => chat.callsOf("bot_set_model");
  const open = () => fireEvent.click(indicator()!);
  const type = (text: string) => fireEvent.change(search(), { target: { value: text } });
  /** Clicks and lets the host save. */
  const pick = async (target: HTMLElement): Promise<void> => {
    fireEvent.click(target);
    await settle();
  };
  const key = async (init: KeyboardEventInit): Promise<void> => {
    fireEvent.keyDown(search(), init);
    await settle();
  };

  it("shows the Bot's model and reasoning level at the bottom of the composer", async () => {
    await mount();
    const btn = indicator()!;
    expect(btn.closest(".bs-composer-bar")).toBeTruthy();
    expect(btn.querySelector(".bs-model-indicator-name")!.textContent).toBe("Fable 5.2");
    expect(btn.querySelector(".bs-model-indicator-effort")!.textContent).toBe("High");
    const logo = btn.querySelector("svg")!;
    expect(logo.getAttribute("class")).toBe("bs-model-icon");
    expect(logo.getAttribute("data-provider")).toBe("claude");
    expect(btn.getAttribute("aria-label")).toContain("Claude Fable 5.2");
    expect(btn.getAttribute("aria-haspopup")).toBe("dialog");
    expect(btn.getAttribute("aria-expanded")).toBe("false");
    expect(menu()).toBeNull();
    expect(chat.callsOf("bot_model_options")[0]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
    });
  });

  it("names the provider default and a model the user typed", async () => {
    hostState = options({ model: null, effort: null });
    await mount();
    expect(indicator()!.textContent).toBe("Claude default");

    chat.unmount();
    hostState = options({ provider: "codex", model: "gpt-7-preview", effort: "xhigh" });
    await mount();
    expect(indicator()!.querySelector(".bs-model-indicator-name")!.textContent).toBe(
      "gpt-7-preview",
    );
    expect(indicator()!.querySelector(".bs-model-indicator-effort")!.textContent).toBe("XHigh");
    expect(indicator()!.getAttribute("aria-label")).toContain("effort extra high");
  });

  it("shows no indicator when the host gives nothing, on an error, and in a group chat", async () => {
    sdk.transport.onInvoke("bot_model_options", () => undefined);
    await mount();
    expect(indicator()).toBeNull();
    // The rest of the composer is as before.
    expect(chat.container.querySelector('[data-action="send-chat"]')).toBeTruthy();

    chat.unmount();
    sdk.transport.onInvoke("bot_model_options", () => {
      throw new Error("bot `bot_main` not found");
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

  it("opens a popover with providers, models and, below the list, the reasoning levels", async () => {
    await mount();
    open();
    expect(menu()!.getAttribute("role")).toBe("dialog");
    expect(menu()!.getAttribute("aria-label")).toBe("Model and reasoning");
    expect(indicator()!.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement).toBe(search());

    // The providers are one row above the search, each with its mark and its name.
    const row = menu()!.querySelector<HTMLElement>(".bs-model-providers")!;
    expect(row).toBe(menu()!.firstElementChild);
    expect(row.nextElementSibling).toBe(search());
    const tabs = Array.from(row.querySelectorAll<HTMLElement>("[data-model-provider]"));
    expect(tabs.map((b) => b.dataset.modelProvider)).toEqual(["claude", "codex", "agy"]);
    expect(tabs.map((b) => b.textContent)).toEqual(["Claude", "Codex", "Antigravity"]);
    expect(tabs.every((b) => b.querySelector("svg"))).toBe(true);
    expect(tabs.map((b) => b.getAttribute("aria-pressed"))).toEqual(["true", "false", "false"]);
    expect(tabs.map((b) => b.dataset.installed)).toEqual(["true", "false", "true"]);
    expect(tabs[1].getAttribute("aria-label")).toBe("Codex (not installed)");

    expect(rowTexts()).toEqual([
      "Claude Opus 5.5",
      "Claude Sonnet 5.5",
      "Claude Fable 5.2",
      "Claude Haiku 5.5",
      "Claude default",
    ]);
    expect(checked(modelRows())).toEqual(["Claude Fable 5.2"]);
    expect(modelRows()[0].querySelector(".bs-model-key")!.textContent).toBe("⌘1");
    // Enter picks the Bot's model until the user moves.
    expect(modelRows().map((r) => r.dataset.active)).toEqual([
      "false",
      "false",
      "true",
      "false",
      "false",
    ]);
    expect(modelRows()[4].dataset.muted).toBe("true");

    // The levels are one row below the model list, in the same column.
    const list = menu()!.querySelector<HTMLElement>(".bs-model-list")!;
    expect(effortBar().parentElement).toBe(list.parentElement);
    expect(
      list.compareDocumentPosition(effortBar()) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(effortBar().querySelector(".bs-model-efforts-title")!.textContent).toBe("Effort");
    expect(effortRows().map((r) => r.dataset.effort)).toEqual(["", ...ALL]);
    expect(effortRows().map((r) => r.textContent)).toEqual([
      "Default",
      "Low",
      "Med",
      "High",
      "XHigh",
      "Max",
    ]);
    expect(effortRows()[4].getAttribute("aria-label")).toBe("Extra high effort");
    expect(checked(effortRows())).toEqual(["High"]);
    expect(note().hidden).toBe(true);
    // No selectors for access, fast mode or ultracode.
    expect(menu()!.textContent).not.toMatch(/access|fast|ultracode/i);
  });

  it("saves a model and keeps the reasoning level the new model has", async () => {
    await mount();
    open();
    await pick(modelRows().find((r) => r.dataset.modelId === "claude-opus-5-5")!);
    expect(setCalls()).toEqual([
      {
        bot_id: "bot_main",
        project_id: "proj_acme",
        provider: "claude",
        model: "claude-opus-5-5",
        effort: "high",
      },
    ]);
    // The popover stays open for the reasoning level; the indicator shows the new model.
    expect(menu()).toBeTruthy();
    expect(checked(modelRows())).toEqual(["Claude Opus 5.5"]);
    expect(indicator()!.querySelector(".bs-model-indicator-name")!.textContent).toBe("Opus 5.5");

    await pick(effortRows().find((r) => r.dataset.effort === "max")!);
    expect(setCalls()[1]).toMatchObject({ model: "claude-opus-5-5", effort: "max" });
    expect(indicator()!.querySelector(".bs-model-indicator-effort")!.textContent).toBe("Max");

    // "Default" for both: the provider decides.
    await pick(effortRows()[0]);
    await pick(modelRows().find((r) => r.dataset.modelId === "")!);
    expect(setCalls()[3]).toMatchObject({ provider: "claude", model: null, effort: null });
    expect(indicator()!.textContent).toBe("Claude default");
  });

  it("changes the provider, and drops a reasoning level the model does not have", async () => {
    hostState = options({ effort: "max" });
    await mount();
    open();
    fireEvent.click(menu()!.querySelector<HTMLElement>('[data-model-provider="agy"]')!);
    // Nothing of the other provider is chosen yet, so there is no row of levels.
    expect(checked(modelRows())).toEqual([]);
    expect(effortBar().hidden).toBe(true);
    expect(document.activeElement).toBe(search());

    await pick(modelRows().find((r) => r.dataset.modelId === "gemini-4-carbon")!);
    expect(setCalls()[0]).toMatchObject({ provider: "agy", model: "gemini-4-carbon", effort: null });
    expect(effortRows().map((r) => r.dataset.effort)).toEqual(["", "low", "medium", "high"]);

    // A model without levels has no row of levels.
    await pick(modelRows().find((r) => r.dataset.modelId === "gemini-pro-orchestrator")!);
    expect(effortBar().hidden).toBe(true);
  });

  it("does not offer the models of a CLI that is not installed", async () => {
    await mount();
    open();
    fireEvent.click(menu()!.querySelector<HTMLElement>('[data-model-provider="codex"]')!);
    expect(modelRows().every((r) => r.disabled)).toBe(true);
    expect(note().hidden).toBe(false);
    expect(note().dataset.kind).toBe("warning");
    expect(note().textContent).toContain("The Codex CLI is not installed");
    await pick(modelRows()[0]);
    await key({ key: "Enter" });
    await key({ key: "1", metaKey: true });
    expect(setCalls()).toEqual([]);
  });

  it("searches models, takes a typed model name, and works from the keyboard", async () => {
    await mount();
    open();
    type("son");
    expect(rowTexts()).toEqual(["Claude Sonnet 5.5", "Use “son”"]);
    expect(modelRows()[1].dataset.modelCustom).toBe("son");
    // The id matches too; an exact name is not offered as a new one.
    type("claude-haiku-5-5");
    expect(rowTexts()).toEqual(["Claude Haiku 5.5"]);
    type("zzz");
    expect(rowTexts()).toEqual(["Use “zzz”"]);

    type("claude-opus-6");
    await key({ key: "Enter" });
    expect(setCalls()[0]).toMatchObject({ provider: "claude", model: "claude-opus-6" });
    // A typed model shows in the list, checked, when the search is empty again.
    type("");
    expect(checked(modelRows())).toEqual(["claude-opus-6"]);

    // Arrow keys move the row that Enter picks.
    fireEvent.keyDown(search(), { key: "ArrowDown" });
    expect(modelRows().findIndex((r) => r.dataset.active === "true")).toBe(1);
    fireEvent.keyDown(search(), { key: "ArrowUp" });
    fireEvent.keyDown(search(), { key: "ArrowUp" });
    expect(modelRows().findIndex((r) => r.dataset.active === "true")).toBe(modelRows().length - 1);
    fireEvent.keyDown(search(), { key: "ArrowDown" });
    fireEvent.keyDown(search(), { key: "ArrowDown" });
    await key({ key: "Enter" });
    expect(setCalls()[1]).toMatchObject({ model: "claude-sonnet-5-5" });
    // Cmd/Ctrl + digit picks a row by its number.
    await key({ key: "4", metaKey: true });
    expect(setCalls()[2]).toMatchObject({ model: "claude-haiku-5-5" });
  });

  it("keeps the popover, its search text and its focus while the World changes", async () => {
    await mount();
    open();
    const popover = menu();
    const field = search();
    const button = indicator();
    type("opus");
    expect(document.activeElement).toBe(field);

    act(() => sdk.store.loadSnapshot(createSampleSnapshot()));
    act(() => sdk.store.loadSnapshot(createSampleSnapshot()));

    expect(indicator()).toBe(button);
    expect(indicator()!.getAttribute("aria-expanded")).toBe("true");
    expect(menu()).toBe(popover);
    expect(search()).toBe(field);
    expect(field.value).toBe("opus");
    expect(document.activeElement).toBe(field);
    expect(rowTexts()).toEqual(["Claude Opus 5.5", "Use “opus”"]);
  });

  it("closes on Escape, on a click outside, on a second click, and on another Bot", async () => {
    await mount();
    open();
    fireEvent.keyDown(search(), { key: "Escape" });
    expect(menu()).toBeNull();
    expect(indicator()!.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(indicator());

    open();
    // A click in the popover keeps it open.
    fireEvent.pointerDown(search());
    expect(menu()).toBeTruthy();
    fireEvent.pointerDown(document.body);
    expect(menu()).toBeNull();

    open();
    fireEvent.pointerDown(indicator()!);
    open();
    expect(menu()).toBeNull();

    open();
    expect(menu()).toBeTruthy();
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    expect(menu()).toBeNull();
    // It is closed when the user comes back to the first Bot.
    chat.setProps(DM);
    expect(indicator()!.getAttribute("aria-expanded")).toBe("false");
    expect(menu()).toBeNull();
  });

  it("reads the options again when the popover opens", async () => {
    await mount();
    // Somebody changed the Bot in the Bot editor meanwhile.
    hostState = options({ model: "claude-haiku-5-5", effort: null });
    open();
    expect(checked(modelRows())).toEqual(["Claude Fable 5.2"]);
    await settle();
    expect(checked(modelRows())).toEqual(["Claude Haiku 5.5"]);
    expect(indicator()!.querySelector(".bs-model-indicator-name")!.textContent).toBe("Haiku 5.5");
  });

  it("says when a change waits for approval and when the host refuses it", async () => {
    await mount();
    open();
    sdk.transport.onInvoke("bot_set_model", () =>
      options({
        model: "claude-opus-5-5",
        pending_config_trust: true,
        pending_reason: "`acme.neon` is a third-party skin.",
      }),
    );
    await pick(modelRows()[0]);
    expect(note().hidden).toBe(false);
    expect(note().getAttribute("role")).toBe("status");
    expect(note().textContent).toContain("approval window");
    expect(note().textContent).toContain("third-party skin");

    sdk.transport.onInvoke("bot_set_model", () => {
      throw new Error("This Bot's bot.toml waits for your approval.");
    });
    await pick(modelRows()[1]);
    expect(note().dataset.kind).toBe("error");
    expect(note().textContent).toContain("waits for your approval");
    // The rows work again after the failed save.
    expect(modelRows().some((r) => r.disabled)).toBe(false);
  });
});
