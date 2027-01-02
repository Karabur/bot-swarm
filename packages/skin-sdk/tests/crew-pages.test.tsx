// The center: the Overview, the pages that list topics, the top of a topic, and the start box.
import { fireEvent, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { Overview } from "../src/components/crew/Overview.js";
import { StartBox } from "../src/components/crew/StartBox.js";
import { targetOptions } from "../src/components/crew/start-topic.js";
import { TopicHeader } from "../src/components/crew/TopicHeader.js";
import { TopicPage } from "../src/components/crew/TopicPage.js";
import type { CrewPlace, OpenPlace } from "../src/components/crew/topics.js";
import { useCrewTopics } from "../src/components/crew/useCrewTopics.js";
import type { ProjectSaveResult } from "../src/ipc.js";
import type { BotId, BotModelOptions, ModelProvider, ReasoningEffort } from "../src/types.js";
import { composerValue, typeComposer } from "./chat-fixture.js";
import { announceWaiting, crewSdk } from "./crew-fixture.js";
import { callsOf, createTestSdk, hostResult, need, renderWithSdk, type TestSdk } from "./harness.js";

type Page = Extract<CrewPlace, { kind: "page" }>;

function PageOf({
  place,
  onOpen,
  onAboutBot,
}: {
  place: Page;
  onOpen: OpenPlace;
  onAboutBot?: (botId: BotId) => void;
}): ReactNode {
  return <TopicPage place={place} topics={useCrewTopics()} onOpen={onOpen} onAboutBot={onAboutBot} />;
}
function OverviewOf({ onOpen, draft }: { onOpen: OpenPlace; draft?: string }): ReactNode {
  return <Overview topics={useCrewTopics()} onOpen={onOpen} draft={draft} />;
}

const listed = (root: ParentNode): Array<string | null> =>
  Array.from(root.querySelectorAll("[data-topic]")).map((el) => el.getAttribute("data-topic"));
const box = (root: ParentNode) => need<HTMLElement>(root, '[data-field="chat-input"]');

function write(root: ParentNode, text: string): void {
  typeComposer(box(root), text);
  fireEvent.keyDown(box(root), { key: "Enter" });
}

const MODEL_PROVIDERS: ModelProvider[] = [
  {
    id: "claude",
    label: "Claude",
    installed: true,
    custom_models: true,
    models: [
      { id: "claude-fable-5-2", label: "Claude Fable 5.2", efforts: ["low", "medium", "high"] },
      { id: "claude-opus-5-5", label: "Claude Opus 5.5", efforts: ["low", "medium", "high"] },
    ],
  },
  {
    id: "agy",
    label: "Antigravity",
    installed: true,
    custom_models: true,
    models: [{ id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["low", "high"] }],
  },
];

function stubModels(
  sdk: TestSdk,
  initial: Record<string, { provider: string; model: string | null; effort: ReasoningEffort | null }>,
): void {
  const byBot = new Map(Object.entries(initial).map(([k, v]) => [k, { ...v }]));
  const view = (botId: string, projectId: string | null): BotModelOptions | undefined => {
    const state = byBot.get(botId);
    if (!state) return undefined;
    return {
      bot_id: botId,
      project_id: projectId,
      provider: state.provider,
      model: state.model,
      effort: state.effort,
      pending_config_trust: false,
      pending_reason: null,
      providers: MODEL_PROVIDERS,
    };
  };
  sdk.transport.onInvoke("bot_model_options", (args) =>
    view(String(args?.bot_id ?? ""), (args?.project_id as string | null) ?? null),
  );
  sdk.transport.onInvoke("bot_set_model", (args) => {
    const botId = String(args?.bot_id ?? "");
    byBot.set(botId, {
      provider: String(args?.provider ?? "claude"),
      model: (args?.model as string | null) ?? null,
      effort: (args?.effort as ReasoningEffort | null) ?? null,
    });
    return view(botId, (args?.project_id as string | null) ?? null);
  });
}

async function renderPage(sdk: TestSdk, place: Page) {
  const onOpen = vi.fn();
  const view = renderWithSdk(<PageOf place={place} onOpen={onOpen} />, sdk);
  await waitFor(() => expect(listed(view.container).length).toBeGreaterThan(0));
  return { ...view, onOpen, click: (selector: string) => fireEvent.click(need(view.container, selector)) };
}

describe("<TopicPage>", () => {
  it("collapses current and finished topics, and lists them when opened", async () => {
    const page = await renderPage(crewSdk(), { kind: "page", door: "bot", botId: "bot_main" });
    const current = need<HTMLDetailsElement>(page.container, '[data-topic-section="current-chats"]');
    const finished = need<HTMLDetailsElement>(page.container, '[data-topic-section="finished-work"]');
    expect(current.open).toBe(false);
    expect(finished.open).toBe(false);
    fireEvent.click(need(current, "summary"));
    fireEvent.click(need(finished, "summary"));
    expect(current.open).toBe(true);
    expect(finished.open).toBe(true);
    expect(listed(page.container)).toEqual(["sess_tax", "sess_sdk", "sess_free", "sess_old"]);
    // Each row has the last sentence.
    expect(need(page.container, '[data-topic="sess_tax"] .bs-crew-sub').textContent).toBe("The rounding is fixed.");
    expect(need(page.container, '[data-topic="sess_sdk"] .bs-crew-sub').textContent).toBe("You: Use the new version");
    page.click('[data-open-pair="bot_main|proj_acme"]');
    expect(page.onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
    });
    page.click('[data-topic="sess_old"]');
    expect(page.onOpen).toHaveBeenLastCalledWith({
      kind: "topic",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
      sessionId: "sess_old",
    });
  });

  it("opens Bot info from its title and chooses a Project for a new topic", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const onAboutBot = vi.fn();
    const view = renderWithSdk(
      <PageOf
        place={{ kind: "page", door: "bot", botId: "bot_main" }}
        onOpen={onOpen}
        onAboutBot={onAboutBot}
      />,
      sdk,
    );
    await waitFor(() => expect(listed(view.container).length).toBeGreaterThan(0));

    const title = need<HTMLButtonElement>(view.container, '[data-about-bot="bot_main"]');
    expect(title.textContent).toBe("Main");
    expect(view.container.querySelector(".bs-crew-action[data-about-bot]")).toBeNull();
    fireEvent.click(title);
    expect(onAboutBot).toHaveBeenCalledWith("bot_main");

    fireEvent.click(need(view.container, '[data-action="new-topic"]'));
    const menu = view.getByRole("dialog", { name: "Choose a Project" });
    fireEvent.click(need(menu, '[data-target-project="proj_acme"]'));
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
    });
  });

  it("lists the topics of a Project by person, with Everyone first", async () => {
    const page = await renderPage(crewSdk(), { kind: "page", door: "project", projectId: "proj_acme" });
    fireEvent.click(need(page.container, '[data-topic-section="current-chats"] summary'));
    expect(listed(page.container)).toEqual(["sess_tax", "sess_sdk", "sess_doc", "sess_old"]);
    page.click('[data-action="open-everyone"]');
    expect(page.onOpen).toHaveBeenLastCalledWith({ kind: "everyone", projectId: "proj_acme" });
    page.click('[data-face-of="bot_reviewer"]');
    expect(page.onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "project",
      botId: "bot_reviewer",
      projectId: "proj_acme",
    });
    page.click('[data-project-files="proj_acme"]');
    expect(page.onOpen).toHaveBeenLastCalledWith({ kind: "files", projectId: "proj_acme" });
  });

  it("shows one Bot in one Project, and starts a new topic there without a question", async () => {
    const sdk = crewSdk();
    const page = await renderPage(sdk, {
      kind: "page",
      door: "project",
      botId: "bot_main",
      projectId: "proj_acme",
    });
    expect(listed(page.container)).toEqual(["sess_tax", "sess_sdk", "sess_old"]);
    expect(page.container.querySelector('[data-action="choose-target"]')).toBeNull();
    expect(box(page.container).getAttribute("data-placeholder")).toBe(
      "Start a new topic with Main about Acme Billing…",
    );

    write(page.container, "Check the invoices");
    await waitFor(() => expect(page.onOpen).toHaveBeenCalledTimes(1));
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_main", project_id: "proj_acme", session_id: null },
    ]);
    expect(callsOf(sdk, "chat_send_message")).toEqual([
      { bot_id: "bot_main", project_id: "proj_acme", session_id: "sess_new", body: "Check the invoices" },
    ]);
    // The new topic opens on the side the user came from.
    expect(page.onOpen).toHaveBeenLastCalledWith({
      kind: "topic",
      door: "project",
      botId: "bot_main",
      projectId: "proj_acme",
      sessionId: "sess_new",
    });
  });

  it("keeps the text when the first message is not sent", async () => {
    const sdk = crewSdk();
    sdk.transport.onInvoke("chat_send_message", () => {
      throw new Error("no connection");
    });
    const page = await renderPage(sdk, { kind: "page", door: "bot", botId: "bot_main", projectId: null });
    write(page.container, "Plan the week");
    await waitFor(() => expect(page.container.textContent).toContain("no connection"));
    expect(composerValue(box(page.container))).toBe("Plan the week");
    expect(page.onOpen).not.toHaveBeenCalled();
  });

  it("writes to everyone of a Project, or to the Bot the user chooses", async () => {
    const sdk = crewSdk();
    sdk.transport.onInvoke("project_attach_bot", () => ({
      ...hostResult<ProjectSaveResult>("project_attach_bot"),
      pending_config_trust: false,
    }));
    const page = await renderPage(sdk, { kind: "page", door: "project", projectId: "proj_acme" });
    const target = need(page.container, '[data-action="choose-target"]');
    expect(target.textContent).toBe("To: Everyone");
    write(page.container, "Good morning");
    await waitFor(() =>
      expect(page.onOpen).toHaveBeenLastCalledWith({ kind: "everyone", projectId: "proj_acme" }),
    );
    expect(callsOf(sdk, "group_chat_post")[0]).toMatchObject({ project_id: "proj_acme", body: "Good morning" });

    // The Writer is not in the Project: the menu asks before it adds them.
    fireEvent.click(target);
    const menu = page.getByRole("dialog", { name: "Whom do you want to ask?" });
    fireEvent.click(need(menu, '[data-target-bot="bot_writer"]'));
    expect(need(menu, ".bs-picker-confirm-text").textContent).toBe("Add Writer to Acme Billing?");
    expect(callsOf(sdk, "project_attach_bot")).toEqual([]);
    fireEvent.click(need(menu, '[data-action="confirm-add-bot"]'));
    await waitFor(() => expect(target.textContent).toBe("To: Writer"));
    expect(callsOf(sdk, "project_attach_bot")).toEqual([{ project_id: "proj_acme", bot_id: "bot_writer" }]);
    expect(page.queryByRole("dialog")).toBeNull();
  });

  it("shows only the Project name in the selector, starting with General", async () => {
    const page = await renderPage(crewSdk(), { kind: "page", door: "bot", botId: "bot_writer" });
    const target = need(page.container, '[data-action="choose-target"]');
    expect(target.textContent).toBe("General");
    fireEvent.click(target);
    const menu = page.getByRole("dialog", { name: "What is it about?" });
    const search = need(menu, '[data-field="target-search"]');
    expect(document.activeElement).toBe(search);
    fireEvent.keyDown(search, { key: "ArrowDown" });
    fireEvent.keyDown(search, { key: "Enter" });
    expect(target.textContent).toBe("Beta Launch");
  });

  it("lets the user select provider and model before starting a new topic", async () => {
    const sdk = crewSdk();
    stubModels(sdk, {
      bot_main: { provider: "claude", model: "claude-fable-5-2", effort: "high" },
    });
    const page = await renderPage(sdk, {
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
    });

    const indicator = await waitFor(() =>
      need<HTMLButtonElement>(page.container, '[data-action="open-model-menu"]'),
    );
    expect(indicator.textContent).toContain("Fable 5.2");

    fireEvent.click(indicator);
    const menu = need(page.container, '[data-testid="model-menu"]');
    fireEvent.click(need(menu, '[data-model-provider="agy"]'));
    fireEvent.click(need(menu, '[data-model-id="gemini-4-carbon"]'));
    await waitFor(() => expect(indicator.textContent).toContain("Gemini 4 Carbon"));

    expect(callsOf(sdk, "bot_set_model")).toEqual([
      {
        bot_id: "bot_main",
        project_id: "proj_acme",
        provider: "agy",
        model: "gemini-4-carbon",
        effort: "high",
      },
    ]);

    write(page.container, "Investigate billing");
    await waitFor(() => expect(page.onOpen).toHaveBeenCalledTimes(1));
  });

  it("shows model selection on a Project page only after choosing a Bot instead of Everyone", async () => {
    const sdk = crewSdk();
    stubModels(sdk, {
      bot_main: { provider: "claude", model: "claude-fable-5-2", effort: null },
    });
    const page = await renderPage(sdk, { kind: "page", door: "project", projectId: "proj_acme" });
    expect(page.container.querySelector('[data-action="open-model-menu"]')).toBeNull();

    fireEvent.click(need(page.container, '[data-action="choose-target"]'));
    const targetMenu = page.getByRole("dialog", { name: "Whom do you want to ask?" });
    fireEvent.click(need(targetMenu, '[data-target-bot="bot_main"]'));

    const indicator = await waitFor(() =>
      need<HTMLButtonElement>(page.container, '[data-action="open-model-menu"]'),
    );
    expect(indicator.textContent).toContain("Fable 5.2");
  });
});

describe("targetOptions", () => {
  it("has members first, and leaves out the Bots of one other Project", () => {
    const { store } = crewSdk();
    const bots = (projectId: string | null, query?: string) =>
      targetOptions(store, { projectId }, query).map((o) => [o.botId, o.member]);
    expect(bots("proj_beta")).toEqual([[null, true], ["bot_writer", true]]);
    expect(bots("proj_acme", "AUDIT")).toEqual([["bot_reviewer", true]]);
    // General: each Bot, and no "Everyone".
    expect(bots(null)).toEqual([["bot_main", true], ["bot_reviewer", true], ["bot_writer", true]]);
    const projects = (botId: string) =>
      targetOptions(store, { botId }).map((o) => [o.projectId, o.member]);
    expect(projects("bot_writer")).toEqual([[null, true], ["proj_beta", true], ["proj_acme", false]]);
    expect(projects("bot_main")).toEqual([[null, true], ["proj_acme", true]]);
  });
});

describe("<Overview>", () => {
  it("has what needs the user first, then the latest topics", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const view = renderWithSdk(<OverviewOf onOpen={onOpen} />, sdk);
    await waitFor(() => expect(listed(view.container)).toHaveLength(5));
    expect(need(view.container, "h2").textContent).toBe("Nothing waits for you");

    announceWaiting(sdk, [["bot_writer", "proj_beta"], ["bot_reviewer", "proj_acme"]]);
    await waitFor(() => expect(need(view.container, "h2").textContent).toBe("2 decisions wait for you"));
    expect(listed(view.container)[0]).toBe("sess_post");
    fireEvent.click(need(view.container, '[data-decision="bot_reviewer|proj_acme"]'));
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_reviewer",
      projectId: "proj_acme",
    });
  });

  it("writes to the first Bot, or to the one named at the start of the text", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const view = renderWithSdk(<OverviewOf onOpen={onOpen} />, sdk);
    const target = need(view.container, '[data-action="choose-target"]');
    expect(target.textContent).toBe("To: Main");
    typeComposer(box(view.container), "@writer draft a post");
    expect(target.textContent).toBe("To: Writer");
    fireEvent.keyDown(box(view.container), { key: "Enter" });
    await waitFor(() => expect(onOpen).toHaveBeenCalledTimes(1));
    expect(callsOf(sdk, "chat_send_message")[0]).toMatchObject({
      bot_id: "bot_writer",
      project_id: null,
      body: "draft a post",
    });
  });

  it("starts empty with examples that go into the box", async () => {
    const sdk = createTestSdk();
    sdk.store.loadSnapshot({ ...sdk.store.getSnapshot(), sessions: [], projects: [] });
    const view = renderWithSdk(<OverviewOf onOpen={() => {}} />, sdk);
    expect(need(view.container, "h2").textContent).toBe("Hello. What do you need?");
    fireEvent.click(need(view.container, '[data-action="use-example"]'));
    await waitFor(() =>
      expect(composerValue(box(view.container))).toBe("What needs my attention this week?"),
    );
  });

  it("puts the question of the search in the box", async () => {
    const view = renderWithSdk(<OverviewOf onOpen={() => {}} draft="find a film" />, crewSdk());
    await waitFor(() => expect(composerValue(box(view.container))).toBe("find a film"));
  });

  it("shows and switches the model selector as the target Bot changes", async () => {
    const sdk = crewSdk();
    stubModels(sdk, {
      bot_main: { provider: "claude", model: "claude-fable-5-2", effort: null },
      bot_writer: { provider: "agy", model: "gemini-4-carbon", effort: "low" },
    });
    const view = renderWithSdk(<OverviewOf onOpen={() => {}} />, sdk);

    const indicator = await waitFor(() =>
      need<HTMLButtonElement>(view.container, '[data-action="open-model-menu"]'),
    );
    expect(indicator.textContent).toContain("Fable 5.2");

    typeComposer(box(view.container), "@writer draft notes");
    await waitFor(() =>
      expect(need(view.container, '[data-action="open-model-menu"]').textContent).toContain("Gemini 4 Carbon"),
    );

    fireEvent.click(need(view.container, '[data-action="open-model-menu"]'));
    const menu = need(view.container, '[data-testid="model-menu"]');
    fireEvent.click(need(menu, '[data-model-provider="claude"]'));
    fireEvent.click(need(menu, '[data-model-id="claude-opus-5-5"]'));
    await waitFor(() =>
      expect(need(view.container, '[data-action="open-model-menu"]').textContent).toContain("Opus 5.5"),
    );
    expect(callsOf(sdk, "bot_set_model")[0]).toMatchObject({
      bot_id: "bot_writer",
      project_id: null,
      provider: "claude",
      model: "claude-opus-5-5",
    });
  });
});

describe("<StartBox> standalone", () => {
  it("opens the model menu without a containerRef", async () => {
    const sdk = crewSdk();
    stubModels(sdk, {
      bot_main: { provider: "claude", model: "claude-fable-5-2", effort: null },
    });
    const view = renderWithSdk(
      <StartBox botId="bot_main" projectId="proj_acme" door="bot" onOpen={() => {}} />,
      sdk,
    );
    const indicator = await waitFor(() =>
      need<HTMLButtonElement>(view.container, '[data-action="open-model-menu"]'),
    );
    fireEvent.click(indicator);
    const menu = need(document.body, '[data-testid="model-menu"]');
    fireEvent.click(need(menu, '[data-model-id="claude-opus-5-5"]'));
    await waitFor(() => expect(indicator.textContent).toContain("Opus 5.5"));
  });
});

describe("<TopicHeader>", () => {
  it("names the topic, links its Bot, Project and other topics, and finishes it", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const place = {
      kind: "topic",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
      sessionId: "sess_tax",
    } as const;
    function Head(): ReactNode {
      return <TopicHeader place={place} topics={useCrewTopics()} onOpen={onOpen} />;
    }
    const view = renderWithSdk(<Head />, sdk);
    await waitFor(() => expect(need(view.container, "h3").textContent).toBe("Fix the tax rounding"));
    const click = (action: string) => fireEvent.click(need(view.container, `[data-action="${action}"]`));
    expect(need(view.container, '[data-action="open-pair-page"]').textContent).toBe("2 topics here");
    click("open-pair-page");
    const pair = { kind: "page", door: "bot", botId: "bot_main", projectId: "proj_acme" };
    expect(onOpen).toHaveBeenLastCalledWith(pair);
    click("new-topic");
    expect(onOpen).toHaveBeenLastCalledWith(pair);
    click("open-bot-page");
    expect(onOpen).toHaveBeenLastCalledWith({ kind: "page", door: "bot", botId: "bot_main" });
    click("open-project-page");
    expect(onOpen).toHaveBeenLastCalledWith({ kind: "page", door: "project", projectId: "proj_acme" });

    click("finish-topic");
    await waitFor(() =>
      expect(view.container.querySelector('[data-action="finish-topic"]')).toBeNull(),
    );
    expect(callsOf(sdk, "chat_finish")).toEqual([{ session_id: "sess_tax" }]);
  });

  it("changes the title with a click: Enter saves, Esc does not, and empty is automatic", async () => {
    const sdk = crewSdk();
    const place = {
      kind: "topic",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
      sessionId: "sess_tax",
    } as const;
    function Head(): ReactNode {
      return <TopicHeader place={place} topics={useCrewTopics()} onOpen={() => {}} />;
    }
    const view = renderWithSdk(<Head />, sdk);
    const title = () => view.container.querySelector("h3")?.textContent;
    await waitFor(() => expect(title()).toBe("Fix the tax rounding"));
    const edit = (text: string, key: string) => {
      fireEvent.click(need(view.container, '[data-action="rename-topic"]'));
      const input = need<HTMLInputElement>(view.container, '[data-field="topic-title"]');
      fireEvent.change(input, { target: { value: text } });
      fireEvent.keyDown(input, { key });
    };
    edit("Other", "Escape");
    expect(title()).toBe("Fix the tax rounding");
    expect(callsOf(sdk, "chat_rename")).toEqual([]);

    edit(" Tax ", "Enter");
    // It shows at once, and stays when the list has it.
    expect(title()).toBe("Tax");
    expect(callsOf(sdk, "chat_rename")).toEqual([{ session_id: "sess_tax", title: "Tax" }]);
    await waitFor(() => expect(callsOf(sdk, "chat_list").length).toBeGreaterThan(3));
    expect(title()).toBe("Tax");

    edit("", "Enter");
    await waitFor(() => expect(title()).toBe("Automatic title"));

    sdk.transport.onInvoke("chat_rename", () => {
      throw new Error("no such chat");
    });
    edit("Again", "Enter");
    await waitFor(() =>
      expect(view.getByRole("alert").textContent).toBe("Cannot change the title: no such chat"),
    );
    expect(title()).toBe("Automatic title");
  });
});
