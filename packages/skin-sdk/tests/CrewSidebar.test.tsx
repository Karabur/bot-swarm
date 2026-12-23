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
    selected: () => all('[data-selected="true"]', "title"),
  };
}

const MAIN = '[data-bot-group="bot_main"]';
const WRITER = '[data-bot-group="bot_writer"]';
const ACME = '[data-project-group="proj_acme"]';

describe("<CrewSidebar>", () => {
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

  it("opens the list of a Project with its toggle, with Everyone first and a face on each topic", async () => {
    const sdk = crewSdk();
    const onOpen = vi.fn();
    const side = await renderSide(sdk, { onOpen });
    expect(side.topics(ACME)).toEqual([]);
    expect(need(side.container, `${ACME} .bs-crew-count`).textContent).toBe("3");
    side.click('[data-toggle-list="project:proj_acme"]');
    expect(side.topics(ACME)).toEqual(["sess_tax", "sess_sdk", "sess_doc"]);
    expect(side.row(`${ACME} [data-chat-session-id="sess_doc"] .bs-face`)).not.toBeNull();
    expect(onOpen).not.toHaveBeenCalled();

    side.click(`${ACME} [data-action="open-everyone"]`);
    expect(onOpen).toHaveBeenLastCalledWith({ kind: "everyone", projectId: "proj_acme" });
    side.click(`${ACME} [data-chat-session-id="sess_doc"]`);
    expect(onOpen).toHaveBeenLastCalledWith({
      kind: "topic",
      door: "project",
      botId: "bot_writer",
      projectId: "proj_acme",
      sessionId: "sess_doc",
    });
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
    expect(side.row(`${ACME} [data-sign="needs"]`)).not.toBeNull();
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
});
