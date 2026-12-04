// The model indicator and selector of the chat composer (`<bs-chat-pane>`).
import { beforeEach, describe, expect, it } from "vitest";
import {
  BsChatPane,
  SkinSdkClient,
  WorldStore,
  registerAllSkinSdkElements,
  setSkinIpcTransport,
} from "../src/index.js";
import type { BotModelOptions, ModelProvider, ReasoningEffort } from "../src/index.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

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

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("<bs-chat-pane> model indicator and selector", () => {
  let transport: MockIpcTransport;
  let client: SkinSdkClient;
  let store: WorldStore;
  /** What the mock host holds for the Bot. */
  let hostState: BotModelOptions;

  beforeEach(() => {
    document.body.innerHTML = "";
    registerAllSkinSdkElements();
    transport = new MockIpcTransport();
    setSkinIpcTransport(transport);
    client = new SkinSdkClient(transport);
    store = new WorldStore(client);
    store.loadSnapshot(createSampleSnapshot());
    hostState = options();
    transport.onInvoke("bot_model_options", () => hostState);
    transport.onInvoke("bot_set_model", (args) => {
      hostState = options({
        provider: String(args?.provider),
        model: (args?.model as string | null) ?? null,
        effort: (args?.effort as ReasoningEffort | null) ?? null,
      });
      return hostState;
    });
  });

  async function mount(): Promise<BsChatPane> {
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "dm";
    chat.botId = "bot_main";
    chat.projectId = "proj_acme";
    document.body.appendChild(chat);
    await tick();
    return chat;
  }

  const root = (chat: BsChatPane) => chat.shadowRoot!;
  const indicator = (chat: BsChatPane) =>
    root(chat).querySelector<HTMLButtonElement>('[data-action="open-model-menu"]');
  const menu = (chat: BsChatPane) =>
    root(chat).querySelector<HTMLElement>('[data-testid="model-menu"]')!;
  const search = (chat: BsChatPane) =>
    menu(chat).querySelector<HTMLInputElement>('[data-field="model-search"]')!;
  const modelRows = (chat: BsChatPane) =>
    Array.from(menu(chat).querySelectorAll<HTMLButtonElement>(".bs-model-list .bs-model-row"));
  const rowTexts = (chat: BsChatPane) =>
    modelRows(chat).map((r) => r.querySelector(".bs-model-row-label")!.textContent);
  const effortRows = (chat: BsChatPane) =>
    Array.from(menu(chat).querySelectorAll<HTMLButtonElement>(".bs-model-efforts .bs-model-effort"));
  const checked = (rows: HTMLButtonElement[]) =>
    rows
      .filter((r) => r.getAttribute("aria-pressed") === "true")
      .map((r) => (r.querySelector(".bs-model-row-label") ?? r).textContent);
  const setCalls = () => transport.calls.filter((c) => c.cmd === "bot_set_model").map((c) => c.args);
  const type = (chat: BsChatPane, text: string) => {
    search(chat).value = text;
    search(chat).dispatchEvent(new Event("input"));
  };
  const key = (target: HTMLElement, init: KeyboardEventInit) =>
    target.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));

  it("shows the Bot's model and reasoning level at the bottom of the composer", async () => {
    const chat = await mount();
    const btn = indicator(chat)!;
    expect(btn.closest(".bs-composer-bar")).toBeTruthy();
    expect(btn.querySelector(".bs-model-indicator-name")!.textContent).toBe("Fable 5.2");
    expect(btn.querySelector(".bs-model-indicator-effort")!.textContent).toBe("High");
    expect(btn.querySelector("svg")).toBeTruthy();
    expect(btn.getAttribute("aria-label")).toContain("Claude Fable 5.2");
    expect(btn.getAttribute("aria-expanded")).toBe("false");
    expect(menu(chat).hidden).toBe(true);
    expect(transport.calls.filter((c) => c.cmd === "bot_model_options")[0].args).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
    });
  });

  it("names the provider default and a model the user typed", async () => {
    hostState = options({ model: null, effort: null });
    let chat = await mount();
    expect(indicator(chat)!.textContent).toBe("Claude default");

    document.body.innerHTML = "";
    hostState = options({ provider: "codex", model: "gpt-7-preview", effort: "xhigh" });
    chat = await mount();
    expect(indicator(chat)!.querySelector(".bs-model-indicator-name")!.textContent).toBe(
      "gpt-7-preview",
    );
    expect(indicator(chat)!.querySelector(".bs-model-indicator-effort")!.textContent).toBe(
      "XHigh",
    );
    expect(indicator(chat)!.getAttribute("aria-label")).toContain("effort extra high");
  });

  it("shows no indicator when the host gives nothing, on an error, and in a group chat", async () => {
    transport.onInvoke("bot_model_options", () => undefined);
    let chat = await mount();
    expect(indicator(chat)).toBeNull();
    // The rest of the composer is as before.
    expect(root(chat).querySelector('[data-action="send-chat"]')).toBeTruthy();

    document.body.innerHTML = "";
    transport.onInvoke("bot_model_options", () => {
      throw new Error("bot `bot_main` not found");
    });
    chat = await mount();
    expect(indicator(chat)).toBeNull();

    document.body.innerHTML = "";
    transport.onInvoke("bot_model_options", () => hostState);
    chat = await mount();
    expect(indicator(chat)).toBeTruthy();
    chat.mode = "group";
    await tick();
    expect(indicator(chat)).toBeNull();
  });

  it("opens a popover with providers, models and, below the list, the reasoning levels", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    expect(menu(chat).hidden).toBe(false);
    expect(indicator(chat)!.getAttribute("aria-expanded")).toBe("true");

    // The providers are one row above the search, each with its mark and its name.
    const row = menu(chat).querySelector<HTMLElement>(".bs-model-providers")!;
    expect(row).toBe(menu(chat).firstElementChild);
    expect(row.nextElementSibling).toBe(search(chat));
    const tabs = Array.from(row.querySelectorAll<HTMLElement>("[data-model-provider]"));
    expect(tabs.map((b) => b.dataset.modelProvider)).toEqual(["claude", "codex", "agy"]);
    expect(tabs.map((b) => b.textContent)).toEqual(["Claude", "Codex", "Antigravity"]);
    expect(tabs.every((b) => b.querySelector("svg"))).toBe(true);
    expect(tabs.map((b) => b.getAttribute("aria-pressed"))).toEqual(["true", "false", "false"]);
    expect(tabs[1].getAttribute("aria-label")).toBe("Codex (not installed)");

    expect(rowTexts(chat)).toEqual([
      "Claude Opus 5.5",
      "Claude Sonnet 5.5",
      "Claude Fable 5.2",
      "Claude Haiku 5.5",
      "Claude default",
    ]);
    expect(checked(modelRows(chat))).toEqual(["Claude Fable 5.2"]);
    expect(modelRows(chat)[0].querySelector(".bs-model-key")!.textContent).toBe("⌘1");

    // The levels are one row below the model list, in the same column.
    const bar = menu(chat).querySelector<HTMLElement>(".bs-model-efforts")!;
    const list = menu(chat).querySelector<HTMLElement>(".bs-model-list")!;
    expect(bar.parentElement).toBe(list.parentElement);
    expect(list.compareDocumentPosition(bar) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(bar.querySelector(".bs-model-efforts-title")!.textContent).toBe("Effort");
    expect(effortRows(chat).map((r) => r.dataset.effort)).toEqual(["", ...ALL]);
    expect(effortRows(chat).map((r) => r.textContent)).toEqual([
      "Default",
      "Low",
      "Med",
      "High",
      "XHigh",
      "Max",
    ]);
    expect(effortRows(chat)[4].getAttribute("aria-label")).toBe("Extra high effort");
    expect(checked(effortRows(chat))).toEqual(["High"]);
    // No selectors for access, fast mode or ultracode.
    expect(menu(chat).textContent).not.toMatch(/access|fast|ultracode/i);
  });

  it("saves a model and keeps the reasoning level the new model has", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    modelRows(chat)
      .find((r) => r.dataset.modelId === "claude-opus-5-5")!
      .click();
    await tick();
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
    expect(menu(chat).hidden).toBe(false);
    expect(checked(modelRows(chat))).toEqual(["Claude Opus 5.5"]);
    expect(indicator(chat)!.querySelector(".bs-model-indicator-name")!.textContent).toBe("Opus 5.5");

    effortRows(chat)
      .find((r) => r.dataset.effort === "max")!
      .click();
    await tick();
    expect(setCalls()[1]).toMatchObject({ model: "claude-opus-5-5", effort: "max" });
    expect(indicator(chat)!.querySelector(".bs-model-indicator-effort")!.textContent).toBe("Max");

    // "Default" for both: the provider decides.
    effortRows(chat)[0].click();
    await tick();
    modelRows(chat)
      .find((r) => r.dataset.modelId === "")!
      .click();
    await tick();
    expect(setCalls()[3]).toMatchObject({ provider: "claude", model: null, effort: null });
    expect(indicator(chat)!.textContent).toBe("Claude default");
  });

  it("changes the provider, and drops a reasoning level the model does not have", async () => {
    hostState = options({ effort: "max" });
    const chat = await mount();
    indicator(chat)!.click();
    menu(chat).querySelector<HTMLElement>('[data-model-provider="agy"]')!.click();
    // Nothing of the other provider is chosen yet, so there is no row of levels.
    expect(checked(modelRows(chat))).toEqual([]);
    expect(menu(chat).querySelector<HTMLElement>(".bs-model-efforts")!.hidden).toBe(true);

    modelRows(chat)
      .find((r) => r.dataset.modelId === "gemini-4-carbon")!
      .click();
    await tick();
    expect(setCalls()[0]).toMatchObject({ provider: "agy", model: "gemini-4-carbon", effort: null });
    expect(effortRows(chat).map((r) => r.dataset.effort)).toEqual(["", "low", "medium", "high"]);

    // A model without levels has no row of levels.
    modelRows(chat)
      .find((r) => r.dataset.modelId === "gemini-pro-orchestrator")!
      .click();
    await tick();
    expect(menu(chat).querySelector<HTMLElement>(".bs-model-efforts")!.hidden).toBe(true);
  });

  it("does not offer the models of a CLI that is not installed", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    menu(chat).querySelector<HTMLElement>('[data-model-provider="codex"]')!.click();
    expect(modelRows(chat).every((r) => r.disabled)).toBe(true);
    expect(menu(chat).querySelector(".bs-model-note")!.textContent).toContain(
      "The Codex CLI is not installed",
    );
    modelRows(chat)[0].click();
    key(search(chat), { key: "Enter" });
    key(search(chat), { key: "1", metaKey: true });
    await tick();
    expect(setCalls()).toEqual([]);
  });

  it("searches models, takes a typed model name, and works from the keyboard", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    type(chat, "son");
    expect(rowTexts(chat)).toEqual(["Claude Sonnet 5.5", "Use “son”"]);
    // The id matches too; an exact name is not offered as a new one.
    type(chat, "claude-haiku-5-5");
    expect(rowTexts(chat)).toEqual(["Claude Haiku 5.5"]);
    type(chat, "zzz");
    expect(rowTexts(chat)).toEqual(["Use “zzz”"]);

    type(chat, "claude-opus-6");
    key(search(chat), { key: "Enter" });
    await tick();
    expect(setCalls()[0]).toMatchObject({ provider: "claude", model: "claude-opus-6" });
    // A typed model shows in the list, checked, when the search is empty again.
    type(chat, "");
    expect(checked(modelRows(chat))).toEqual(["claude-opus-6"]);

    // Arrow keys move the row that Enter picks.
    key(search(chat), { key: "ArrowDown" });
    const active = modelRows(chat).findIndex((r) => r.dataset.active === "true");
    expect(active).toBe(1);
    key(search(chat), { key: "Enter" });
    await tick();
    expect(setCalls()[1]).toMatchObject({ model: "claude-sonnet-5-5" });
    // Cmd/Ctrl + digit picks a row by its number.
    key(search(chat), { key: "4", metaKey: true });
    await tick();
    expect(setCalls()[2]).toMatchObject({ model: "claude-haiku-5-5" });
  });

  it("keeps the popover, its search text and its focus while the World changes", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    const popover = menu(chat);
    const field = search(chat);
    type(chat, "opus");
    expect(chat.shadowRoot!.activeElement).toBe(field);
    const before = indicator(chat);

    store.loadSnapshot(createSampleSnapshot());
    store.loadSnapshot(createSampleSnapshot());

    // The composer was built again; the popover was not.
    expect(indicator(chat)).not.toBe(before);
    expect(indicator(chat)!.getAttribute("aria-expanded")).toBe("true");
    expect(menu(chat)).toBe(popover);
    expect(search(chat)).toBe(field);
    expect(field.value).toBe("opus");
    expect(chat.shadowRoot!.activeElement).toBe(field);
    expect(rowTexts(chat)).toEqual(["Claude Opus 5.5", "Use “opus”"]);
  });

  it("closes on Escape, on a click outside, on a second click, and on another Bot", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    key(search(chat), { key: "Escape" });
    expect(menu(chat).hidden).toBe(true);
    expect(indicator(chat)!.getAttribute("aria-expanded")).toBe("false");
    expect(chat.shadowRoot!.activeElement).toBe(indicator(chat));

    indicator(chat)!.click();
    // A click in the popover keeps it open.
    search(chat).dispatchEvent(new Event("pointerdown", { bubbles: true, composed: true }));
    expect(menu(chat).hidden).toBe(false);
    document.body.dispatchEvent(new Event("pointerdown", { bubbles: true, composed: true }));
    expect(menu(chat).hidden).toBe(true);

    indicator(chat)!.click();
    indicator(chat)!.click();
    expect(menu(chat).hidden).toBe(true);

    indicator(chat)!.click();
    chat.botId = "bot_reviewer";
    expect(menu(chat).hidden).toBe(true);
  });

  it("reads the options again when the popover opens", async () => {
    const chat = await mount();
    // Somebody changed the Bot in the Bot editor meanwhile.
    hostState = options({ model: "claude-haiku-5-5", effort: null });
    indicator(chat)!.click();
    expect(checked(modelRows(chat))).toEqual(["Claude Fable 5.2"]);
    await tick();
    expect(checked(modelRows(chat))).toEqual(["Claude Haiku 5.5"]);
    expect(indicator(chat)!.querySelector(".bs-model-indicator-name")!.textContent).toBe(
      "Haiku 5.5",
    );
  });

  it("says when a change waits for approval and when the host refuses it", async () => {
    const chat = await mount();
    indicator(chat)!.click();
    transport.onInvoke("bot_set_model", () =>
      options({
        model: "claude-opus-5-5",
        pending_config_trust: true,
        pending_reason: "`acme.neon` is a third-party skin.",
      }),
    );
    modelRows(chat)[0].click();
    await tick();
    const note = menu(chat).querySelector<HTMLElement>(".bs-model-note")!;
    expect(note.hidden).toBe(false);
    expect(note.textContent).toContain("approval window");
    expect(note.textContent).toContain("third-party skin");

    transport.onInvoke("bot_set_model", () => {
      throw new Error("This Bot's bot.toml waits for your approval.");
    });
    modelRows(chat)[1].click();
    await tick();
    expect(note.dataset.kind).toBe("error");
    expect(note.textContent).toContain("waits for your approval");
    // The rows work again after the failed save.
    expect(modelRows(chat).some((r) => r.disabled)).toBe(false);
  });
});
