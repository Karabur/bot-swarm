// The center: the Overview, the pages that list topics, the top of a topic, and the start box.
import { fireEvent, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { Overview } from "../src/components/crew/Overview.js";
import { targetOptions } from "../src/components/crew/start-topic.js";
import { TopicHeader } from "../src/components/crew/TopicHeader.js";
import { TopicPage } from "../src/components/crew/TopicPage.js";
import type { CrewPlace, OpenPlace } from "../src/components/crew/topics.js";
import { useCrewTopics } from "../src/components/crew/useCrewTopics.js";
import type { ProjectSaveResult } from "../src/ipc.js";
import { announceWaiting, crewSdk } from "./crew-fixture.js";
import { callsOf, createTestSdk, hostResult, need, renderWithSdk, type TestSdk } from "./harness.js";

type Page = Extract<CrewPlace, { kind: "page" }>;

function PageOf({ place, onOpen }: { place: Page; onOpen: OpenPlace }): ReactNode {
  return <TopicPage place={place} topics={useCrewTopics()} onOpen={onOpen} />;
}
function OverviewOf({ onOpen, draft }: { onOpen: OpenPlace; draft?: string }): ReactNode {
  return <Overview topics={useCrewTopics()} onOpen={onOpen} draft={draft} />;
}

const listed = (root: ParentNode): Array<string | null> =>
  Array.from(root.querySelectorAll("[data-topic]")).map((el) => el.getAttribute("data-topic"));
const box = (root: ParentNode) => need<HTMLTextAreaElement>(root, '[data-field="chat-input"]');

function write(root: ParentNode, text: string): void {
  fireEvent.change(box(root), { target: { value: text } });
  fireEvent.keyDown(box(root), { key: "Enter" });
}

async function renderPage(sdk: TestSdk, place: Page) {
  const onOpen = vi.fn();
  const view = renderWithSdk(<PageOf place={place} onOpen={onOpen} />, sdk);
  await waitFor(() => expect(listed(view.container).length).toBeGreaterThan(0));
  return { ...view, onOpen, click: (selector: string) => fireEvent.click(need(view.container, selector)) };
}

describe("<TopicPage>", () => {
  it("lists the topics of a Bot by Project, with the finished ones at the end", async () => {
    const page = await renderPage(crewSdk(), { kind: "page", door: "bot", botId: "bot_main" });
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

  it("lists the topics of a Project by person, with Everyone first", async () => {
    const page = await renderPage(crewSdk(), { kind: "page", door: "project", projectId: "proj_acme" });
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
    expect(box(page.container).placeholder).toBe("Start a new topic with Main about Acme Billing…");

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
    expect(box(page.container).value).toBe("Plan the week");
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

  it("asks what a topic with a Bot is about: General at first", async () => {
    const page = await renderPage(crewSdk(), { kind: "page", door: "bot", botId: "bot_writer" });
    const target = need(page.container, '[data-action="choose-target"]');
    expect(target.textContent).toBe("About: General");
    fireEvent.click(target);
    const menu = page.getByRole("dialog", { name: "What is it about?" });
    const search = need(menu, '[data-field="target-search"]');
    expect(document.activeElement).toBe(search);
    fireEvent.keyDown(search, { key: "ArrowDown" });
    fireEvent.keyDown(search, { key: "Enter" });
    expect(target.textContent).toBe("About: Beta Launch");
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
    fireEvent.change(box(view.container), { target: { value: "@writer draft a post" } });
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
    await waitFor(() => expect(box(view.container).value).toBe("What needs my attention this week?"));
  });

  it("puts the question of the search in the box", async () => {
    const view = renderWithSdk(<OverviewOf onOpen={() => {}} draft="find a film" />, crewSdk());
    await waitFor(() => expect(box(view.container).value).toBe("find a film"));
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
