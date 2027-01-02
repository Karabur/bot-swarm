// The left side: the crew and the Projects, each with its topics, and the search.
import { fireEvent, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { CrewSidebar } from "../src/components/crew/CrewSidebar.js";
import type { CrewPlace, OpenPlace } from "../src/components/crew/topics.js";
import { useCrewTopics } from "../src/components/crew/useCrewTopics.js";
import { announceWaiting, crewSdk } from "./crew-fixture.js";
import { callsOf, need, renderWithSdk, type TestSdk } from "./harness.js";

const OVERVIEW: CrewPlace = { kind: "overview" };

function Side({ place = OVERVIEW, onOpen = () => {} }: { place?: CrewPlace; onOpen?: OpenPlace }): ReactNode {
  return <CrewSidebar topics={useCrewTopics()} place={place} onOpen={onOpen} />;
}

async function renderSide(sdk: TestSdk, props: { place?: CrewPlace; onOpen?: OpenPlace } = {}) {
  const view = renderWithSdk(<Side {...props} />, sdk);
  await waitFor(() => expect(view.container.querySelector('[data-chat-session-id="sess_tax"]')).not.toBeNull());
  const all = (selector: string, attr: string): Array<string | null> =>
    Array.from(view.container.querySelectorAll(selector)).map((el) => el.getAttribute(attr));
  return {
    ...view,
    click: (selector: string) => fireEvent.click(need(view.container, selector)),
    row: (selector: string) => view.container.querySelector(selector),
    /** The topics under a Bot or a Project, from the top. */
    topics: (group: string) => all(`${group} [data-chat-session-id]`, "data-chat-session-id"),
    /** The Bots listed under a Project, from the top. */
    projectBots: (group: string) => all(`${group} [data-project-bot]`, "data-project-bot"),
    selected: () => all('[data-selected="true"]', "title"),
  };
}

const MAIN = '[data-bot-group="bot_main"]';
const WRITER = '[data-bot-group="bot_writer"]';
const ACME = '[data-project-group="proj_acme"]';

describe("<CrewSidebar>", () => {
  it("switches between Bots and Projects views with two icons, keyboard arrows, and remembers the view", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    const botsTab = () => need<HTMLButtonElement>(side.container, '[data-sidebar-view="bot"]');
    const projectsTab = () => need<HTMLButtonElement>(side.container, '[data-sidebar-view="project"]');

    expect(botsTab().getAttribute("aria-selected")).toBe("true");
    expect(projectsTab().getAttribute("aria-selected")).toBe("false");
    expect(side.row(MAIN)).not.toBeNull();
    expect(side.row(ACME)).toBeNull();

    // Clicking the Projects icon shows Projects and hides Bots without changing the open place.
    fireEvent.click(projectsTab());
    expect(projectsTab().getAttribute("aria-selected")).toBe("true");
    expect(botsTab().getAttribute("aria-selected")).toBe("false");
    expect(side.row(ACME)).not.toBeNull();
    expect(side.row(MAIN)).toBeNull();
    expect(onOpen).not.toHaveBeenCalled();

    // Remembers the chosen view across remount.
    side.unmount();
    const again = renderWithSdk(<Side onOpen={onOpen} />, sdk);
    await waitFor(() => expect(again.container.querySelector(ACME)).not.toBeNull());
    expect(again.container.querySelector(MAIN)).toBeNull();

    // Arrow keys switch between the two icons and move focus.
    const againProjects = need<HTMLButtonElement>(again.container, '[data-sidebar-view="project"]');
    const againBots = need<HTMLButtonElement>(again.container, '[data-sidebar-view="bot"]');
    fireEvent.keyDown(againProjects, { key: "ArrowLeft" });
    expect(againBots.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(againBots);
    expect(again.container.querySelector(MAIN)).not.toBeNull();
    expect(again.container.querySelector(ACME)).toBeNull();
  });

  it("lists the open topics of each Bot: together by Project, General last, with the Project's mark", async () => {
    const side = await renderSide(crewSdk());
    // General is newer, but it is last. The finished topic is not here.
    expect(side.topics(MAIN)).toEqual(["sess_tax", "sess_sdk", "sess_free"]);
    expect(side.topics(WRITER)).toEqual(["sess_doc", "sess_post"]);
    const mark = (id: string) => need(side.container, `${MAIN} [data-chat-session-id="${id}"] .bs-proj-glyph`);
    expect(mark("sess_tax").textContent).toBe("AB");
    expect(mark("sess_free").getAttribute("data-project-icon")).toBe("general");
    // A Bot without a topic has no list, and says what it does.
    expect(side.row('[data-toggle-list="bot:bot_reviewer"]')).toBeNull();
    expect(need(side.container, '[data-bot-id="bot_reviewer"]').textContent).toContain("Free");
  });

  it("opens a Project with Everyone, all Bots in the Project, and their topics underneath", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    side.click('[data-sidebar-view="project"]');
    expect(side.topics(ACME)).toEqual([]);
    expect(side.projectBots(ACME)).toEqual([]);
    expect(need(side.container, `${ACME} .bs-crew-count`).textContent).toBe("3");
    side.click('[data-toggle-list="project:proj_acme"]');
    // Reviewer has no open topic in Acme Billing yet, and still shows up under it.
    expect(side.projectBots(ACME)).toEqual(["bot_main", "bot_reviewer", "bot_writer"]);
    expect(side.topics(ACME)).toEqual(["sess_tax", "sess_sdk", "sess_doc"]);
    expect(side.row(`${ACME} [data-project-bot="bot_reviewer"] .bs-face`)).not.toBeNull();
    expect(side.row('[data-toggle-group="project:proj_acme/bot_reviewer"]')).toBeNull();
    expect(onOpen).not.toHaveBeenCalled();

    side.click(`${ACME} [data-action="open-everyone"]`);
    expect(onOpen).toHaveBeenLastCalledWith({ kind: "everyone", projectId: "proj_acme" });
    side.click(`${ACME} [data-project-bot="bot_reviewer"]`);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "project",
      botId: "bot_reviewer",
      projectId: "proj_acme",
    });
    side.click(`${ACME} [data-project-bot="bot_main"]`);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "project",
      botId: "bot_main",
      projectId: "proj_acme",
    });
    side.click(`${ACME} [data-chat-session-id="sess_doc"]`);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "topic",
      door: "project",
      botId: "bot_writer",
      projectId: "proj_acme",
      sessionId: "sess_doc",
    });
  });

  it("folds a Bot's topics under a Project, selects the Bot row, and unfolds when a topic opens", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    side.click('[data-sidebar-view="project"]');
    side.click('[data-toggle-list="project:proj_acme"]');
    side.click('[data-toggle-group="project:proj_acme/bot_main"]');
    expect(side.topics(ACME)).toEqual(["sess_doc"]);
    const botRow = need(side.container, `${ACME} [data-project-bot="bot_main"]`);
    expect(botRow.textContent).toBe("Main2");

    // Clicking the Bot row opens its page in the Project and does not unfold its topics.
    fireEvent.click(botRow);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "project",
      botId: "bot_main",
      projectId: "proj_acme",
    });
    side.rerender(<Side place={{ kind: "page", door: "project", botId: "bot_main", projectId: "proj_acme" }} onOpen={onOpen} />);
    expect(side.topics(ACME)).toEqual(["sess_doc"]);
    expect(side.selected()).toEqual(["Main: 2 topics"]);

    // Opening one of its topics via the Project door unfolds it and selects the topic.
    const topic = { kind: "topic", door: "project", botId: "bot_main", projectId: "proj_acme", sessionId: "sess_tax" } as const;
    side.rerender(<Side place={topic} onOpen={onOpen} />);
    expect(side.topics(ACME)).toEqual(["sess_tax", "sess_sdk", "sess_doc"]);
    expect(side.selected()).toEqual(["Fix the tax rounding · Main"]);

    // Folding again keeps the Bot row selected while the topic stays open.
    side.click('[data-toggle-group="project:proj_acme/bot_main"]');
    expect(side.topics(ACME)).toEqual(["sess_doc"]);
    expect(side.selected()).toEqual(["Main: 2 topics"]);

    // Selecting a Bot with no open topics highlights its row under the Project.
    side.rerender(<Side place={{ kind: "page", door: "project", botId: "bot_reviewer", projectId: "proj_acme" }} onOpen={onOpen} />);
    expect(side.selected()).toEqual(["Reviewer"]);
  });

  it("makes the topics of one Project one line that opens the Bot in the Project, and remembers it", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    // One topic is one line already: only a group of two or more has the button.
    expect(side.container.querySelectorAll(`${MAIN} [data-toggle-group]`)).toHaveLength(1);
    side.click('[data-toggle-group="bot:bot_main/proj_acme"]');
    expect(side.topics(MAIN)).toEqual(["sess_free"]);
    const line = need(side.container, '[data-group-line="bot:bot_main/proj_acme"]');
    expect(line.textContent).toBe("ABAcme Billing2");
    fireEvent.click(line);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
    });

    side.unmount();
    const again = renderWithSdk(<Side />, sdk);
    await waitFor(() => expect(again.container.querySelector("[data-group-line]")).not.toBeNull());
  });

  it("selects a topic only on the side it was opened from, and opens the list it is in", async () => {
    const sdk = crewSdk();
    const topic = { kind: "topic", botId: "bot_main", projectId: "proj_acme", sessionId: "sess_tax" } as const;
    const side = await renderSide(sdk, { place: { ...topic, door: "bot" } });
    expect(side.selected()).toEqual(["Fix the tax rounding · Acme Billing"]);

    side.rerender(<Side place={{ ...topic, door: "project" }} />);
    expect(side.topics(ACME)).toContain("sess_tax");
    expect(side.selected()).toEqual(["Fix the tax rounding · Main"]);

    // The user can close the list again: the Project is selected then.
    side.click('[data-toggle-list="project:proj_acme"]');
    expect(side.selected()).toEqual(["Acme Billing"]);
    // It does not open or close by itself.
    side.rerender(<Side />);
    expect(side.topics(ACME)).toEqual([]);
    side.click('[data-sidebar-view="bot"]');
    expect(side.topics(MAIN)).toHaveLength(3);
  });

  it("counts what needs the user on the Overview and marks the topic", async () => {
    const sdk = crewSdk();
    const side = await renderSide(sdk);
    expect(side.row('[data-action="open-overview"] .bs-approval-badge')).toBeNull();
    // The Reviewer has no topic: its question counts too.
    announceWaiting(sdk, [["bot_main", "proj_acme"], ["bot_reviewer", "proj_acme"]]);
    await waitFor(() =>
      expect(side.row('[data-action="open-overview"] .bs-approval-badge')?.textContent).toBe("2"),
    );
    expect(side.row('[data-chat-session-id="sess_tax"] [data-sign="needs"]')).not.toBeNull();
    expect(side.row('[data-chat-session-id="sess_sdk"] [data-sign]')).toBeNull();
    side.click('[data-sidebar-view="project"]');
    expect(side.row(`${ACME} [data-sign="needs"]`)).not.toBeNull();
    // Expanding the Project marks the 0-topic Bot whose approval is waiting there.
    side.click('[data-toggle-list="project:proj_acme"]');
    expect(side.row(`${ACME} [data-project-bot="bot_reviewer"] [data-sign="needs"]`)).not.toBeNull();
  });

  it("starts a new topic from a Bot row, choosing a Project in Bots view or opening directly under a Project", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });

    // In Bots view, clicking the Bot row's new-topic button opens the Project chooser.
    const newTopicBtn = need<HTMLButtonElement>(side.container, '[data-new-topic="bot_main"]');
    expect(newTopicBtn.getAttribute("aria-label")).toBe("New topic with Main");
    fireEvent.click(newTopicBtn);
    const menu = side.getByRole("dialog", { name: "Choose a Project" });
    fireEvent.click(need(menu, '[data-target-project="proj_acme"]'));
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
    });

    // Picking General opens the Bot's General page.
    fireEvent.click(newTopicBtn);
    const generalMenu = side.getByRole("dialog", { name: "Choose a Project" });
    fireEvent.click(need(generalMenu, '[data-target-project=""]'));
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: null,
    });

    // Under a Project, the Bot row's new-topic button opens that Bot in the Project directly.
    side.click('[data-sidebar-view="project"]');
    side.click('[data-toggle-list="project:proj_acme"]');
    const projectBotBtn = need<HTMLButtonElement>(
      side.container,
      '[data-new-topic="proj_acme:bot_writer"]',
    );
    expect(projectBotBtn.getAttribute("aria-label")).toBe("New topic with Writer in Acme Billing");
    fireEvent.click(projectBotBtn);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "project",
      botId: "bot_writer",
      projectId: "proj_acme",
    });
  });

  it("opens General directly from a Bot row's new-topic button when there are no Projects", async () => {
    const sdk = crewSdk();
    const snapshot = sdk.store.getSnapshot();
    sdk.store.loadSnapshot({ ...snapshot, projects: [] });
    const onOpen = vi.fn();
    const view = renderWithSdk(<Side onOpen={onOpen} />, sdk);
    await waitFor(() => expect(view.container.querySelector('[data-new-topic="bot_main"]')).not.toBeNull());
    fireEvent.click(need(view.container, '[data-new-topic="bot_main"]'));
    expect(view.queryByRole("dialog")).toBeNull();
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "page",
      door: "bot",
      botId: "bot_main",
      projectId: null,
    });
  });

  it("finishes a topic from its row", async () => {
    const sdk = crewSdk();
    const side = await renderSide(sdk);
    side.click('[data-finish-chat="sess_sdk"]');
    expect(callsOf(sdk, "chat_finish")).toEqual([{ session_id: "sess_sdk" }]);
    await waitFor(() => expect(side.topics(MAIN)).toEqual(["sess_tax", "sess_free"]));
  });

  it("says why a topic cannot be finished", async () => {
    const sdk = crewSdk();
    sdk.transport.onInvoke("chat_finish", () => {
      throw new Error("a turn is running");
    });
    const side = await renderSide(sdk);
    side.click('[data-finish-chat="sess_sdk"]');
    await waitFor(() =>
      expect(side.getByRole("alert").textContent).toBe("Cannot finish the topic: a turn is running"),
    );
  });
});

/** The places of the entries of a list, 100 px each, as happy-dom has no layout. */
function layOut(root: ParentNode, ids: string[]): void {
  ids.forEach((id, index) => {
    need<HTMLElement>(root, `[data-reorder-id="${id}"]`).getBoundingClientRect = () =>
      new DOMRect(0, index * 100, 200, 100);
  });
}

describe("the user's order", () => {
  const BOTS = ["bot_main", "bot_reviewer", "bot_writer"];
  const orderOf = (root: ParentNode) =>
    Array.from(root.querySelectorAll("[data-bot-group]")).map((el) => el.getAttribute("data-bot-group"));

  it("moves a Bot with a drag, shows where it goes, and does not open it", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    expect(orderOf(side.container)).toEqual(BOTS);
    layOut(side.container, BOTS);
    const row = need(side.container, '[data-bot-id="bot_main"]');
    fireEvent.pointerDown(row, { button: 0, clientY: 20 });
    // A small movement is still a click.
    fireEvent.pointerMove(window, { clientY: 23 });
    expect(side.row("[data-dragging]")).toBeNull();
    fireEvent.pointerMove(window, { clientY: 170 });
    expect(side.row("[data-dragging]")?.getAttribute("data-bot-group")).toBe("bot_main");
    expect(side.row('[data-drop="before"]')?.getAttribute("data-bot-group")).toBe("bot_writer");
    fireEvent.pointerUp(window, { clientY: 170 });
    fireEvent.click(row);
    expect(onOpen).not.toHaveBeenCalled();
    const next = ["bot_reviewer", "bot_main", "bot_writer"];
    expect(orderOf(side.container)).toEqual(next);
    expect(callsOf(sdk, "crew_set_order")).toEqual([{ bots: next }]);

    await waitFor(() => {
      fireEvent.click(row);
      expect(onOpen).toHaveBeenLastCalledWith({ kind: "page", door: "bot", botId: "bot_main" });
    });
  });

  it("stops a drag with Esc", async () => {
    const sdk = crewSdk();
    const side = await renderSide(sdk);
    layOut(side.container, BOTS);
    fireEvent.pointerDown(need(side.container, '[data-bot-id="bot_main"]'), { button: 0, clientY: 20 });
    fireEvent.pointerMove(window, { clientY: 290 });
    expect(side.row('[data-drop="after"]')?.getAttribute("data-bot-group")).toBe("bot_writer");
    fireEvent.keyDown(window, { key: "Escape" });
    fireEvent.pointerUp(window, { clientY: 290 });
    expect(orderOf(side.container)).toEqual(BOTS);
    expect(callsOf(sdk, "crew_set_order")).toEqual([]);
  });

  it("moves a Project with the keyboard, and shows Core's order again when it is not saved", async () => {
    const sdk = crewSdk();
    const side = await renderSide(sdk);
    side.click('[data-sidebar-view="project"]');
    const projects = () =>
      Array.from(side.container.querySelectorAll("[data-project-group]")).map((el) =>
        el.getAttribute("data-project-group"),
      );
    const row = need<HTMLElement>(side.container, '[data-project-id="proj_acme"]');
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    expect(callsOf(sdk, "crew_set_order")).toEqual([]);
    fireEvent.keyDown(row, { key: "ArrowDown", altKey: true });
    expect(projects()).toEqual(["proj_beta", "proj_acme"]);
    expect(callsOf(sdk, "crew_set_order")).toEqual([{ projects: ["proj_beta", "proj_acme"] }]);

    sdk.transport.onInvoke("crew_set_order", () => {
      throw new Error("disk full");
    });
    sdk.transport.onInvoke("crew_settings_get", () => ({
      bot_order: [],
      project_order: ["proj_beta", "proj_acme"],
      faces: {},
    }));
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    await waitFor(() => expect(side.getByRole("alert").textContent).toBe("Cannot save the order: disk full"));
    expect(projects()).toEqual(["proj_beta", "proj_acme"]);
  });
});

describe("the search of the left side", () => {
  it("takes the place of the lists, finds people, Projects and topics, and returns with Esc", async () => {
    const side = await renderSide(crewSdk());
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    const input = need<HTMLInputElement>(side.container, '[data-field="crew-search"]');
    expect(document.activeElement).toBe(input);

    fireEvent.change(input, { target: { value: "bill" } });
    expect(side.row("[data-bot-group]")).toBeNull();
    const hits = () =>
      Array.from(side.container.querySelectorAll("[data-hit]")).map((el) => el.getAttribute("data-hit"));
    // Topics with the word in the title come before those that only are in the Project.
    expect(hits()).toEqual([
      "project:proj_acme",
      "topic:sess_doc",
      "topic:sess_tax",
      "topic:sess_sdk",
      "topic:sess_old",
      "ask",
    ]);
    expect(need(side.container, '[data-hit="topic:sess_old"]').textContent).toContain("Finished");

    fireEvent.change(input, { target: { value: "writer beta" } });
    expect(hits()).toEqual(["topic:sess_post", "ask"]);

    fireEvent.keyDown(input, { key: "Escape" });
    expect(input.value).toBe("");
    expect(side.topics(MAIN)).toHaveLength(3);
  });

  it("opens the marked result with Enter, and asks the first Bot when nothing fits", async () => {
    const onOpen = vi.fn();
    const side = await renderSide(crewSdk(), { onOpen });
    const input = need<HTMLInputElement>(side.container, '[data-field="crew-search"]');
    fireEvent.change(input, { target: { value: "writer" } });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "ArrowUp" });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onOpen).toHaveBeenLastCalledWith({ kind: "page", door: "bot", botId: "bot_writer" });
    expect(input.value).toBe("");

    fireEvent.change(input, { target: { value: "find a film" } });
    expect(need(side.container, '[data-hit="ask"]').textContent).toContain("Ask Main: “find a film”");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onOpen).toHaveBeenLastCalledWith({ kind: "overview", draft: "find a film" });
  });

  it("finds words in messages, and opens the topic at the message", async () => {
    const sdk = crewSdk();
    const hit = {
      session_id: "sess_sdk",
      bot_id: "bot_main",
      project_id: "proj_acme",
      msg_id: "ev_7",
      from_user: false,
      snippet: "…the invoice number is wrong",
      created_at_ms: 9,
    };
    sdk.transport.onInvoke("crew_search_messages", () => [
      hit,
      { ...hit, session_id: null, bot_id: null, msg_id: "msg_3", snippet: "Who has the invoice?" },
      // Its topic is gone.
      { ...hit, session_id: "sess_gone", msg_id: "ev_9" },
    ]);
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    const input = need<HTMLInputElement>(side.container, '[data-field="crew-search"]');
    fireEvent.change(input, { target: { value: "in" } });
    fireEvent.change(input, { target: { value: "invoice" } });
    await waitFor(() => expect(side.row('[data-hit="message:ev_7"]')).not.toBeNull());
    // It waits until the user stops typing.
    expect(callsOf(sdk, "crew_search_messages")).toEqual([{ query: "invoice" }]);
    expect(side.row('[data-hit="message:ev_9"]')).toBeNull();
    expect(need(side.container, '[data-hit="message:ev_7"]').textContent).toContain("Upgrade the SDK");

    side.click('[data-hit="message:ev_7"]');
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "topic",
      door: "bot",
      botId: "bot_main",
      projectId: "proj_acme",
      sessionId: "sess_sdk",
      message: { msgId: "ev_7" },
    });
    fireEvent.change(input, { target: { value: "invoice" } });
    side.click('[data-hit="message:msg_3"]');
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "everyone",
      projectId: "proj_acme",
      message: { msgId: "msg_3" },
    });
  });
});
