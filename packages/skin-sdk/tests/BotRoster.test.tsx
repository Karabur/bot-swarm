import { act, fireEvent } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { BotRoster } from "../src/components/BotRoster.js";
import { createTestSdk, renderWithSdk } from "./harness.js";

describe("<BotRoster>", () => {
  it("lists the Project's Bots with their state and marks the selected one", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(
      <BotRoster projectId="proj_acme" selectedBotId="bot_main" />,
      sdk,
    );

    const main = container.querySelector('[data-bot-id="bot_main"]');
    expect(main?.getAttribute("data-selected")).toBe("true");
    expect(main?.querySelector(".bs-bot-name")?.textContent).toBe("Main");
    expect(main?.querySelector(".bs-dot")).toBeTruthy();
    expect(
      container.querySelector('[data-bot-id="bot_reviewer"]')?.getAttribute("data-selected"),
    ).toBe("false");
  });

  it("reports Bot, group chat and edit clicks", () => {
    const sdk = createTestSdk();
    const onSelectBot = vi.fn();
    const onSelectGroup = vi.fn();
    const onEditBot = vi.fn();
    const { container } = renderWithSdk(
      <BotRoster
        projectId="proj_acme"
        onSelectBot={onSelectBot}
        onSelectGroup={onSelectGroup}
        onEditBot={onEditBot}
      />,
      sdk,
    );

    fireEvent.click(container.querySelector('[data-bot-id="bot_reviewer"]')!);
    expect(onSelectBot).toHaveBeenCalledWith("bot_reviewer");

    fireEvent.click(container.querySelector('[data-action="select-group-chat"]')!);
    expect(onSelectGroup).toHaveBeenCalledWith("proj:proj_acme:workspace");

    fireEvent.click(container.querySelector('[data-edit-bot="bot_main"]')!);
    expect(onEditBot).toHaveBeenCalledWith("bot_main");
    expect(onSelectBot).toHaveBeenCalledTimes(1);
  });

  it("selects no Bot while the group chat is open", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(
      <BotRoster projectId="proj_acme" selectedBotId="bot_main" groupActive />,
      sdk,
    );
    expect(
      container.querySelector('[data-action="select-group-chat"]')?.getAttribute("data-selected"),
    ).toBe("true");
    expect(
      container.querySelector('[data-bot-id="bot_main"]')?.getAttribute("data-selected"),
    ).toBe("false");
  });

  it("names the edit button for screen readers (review-3 U22)", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<BotRoster projectId="proj_acme" />, sdk);
    const edit = container.querySelector<HTMLButtonElement>('[data-edit-bot="bot_main"]');
    expect(edit?.getAttribute("aria-label")).toBe("Edit Main");
  });

  it("renders again when the World changes", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(<BotRoster projectId="proj_acme" />, sdk);
    const snapshot = sdk.store.getSnapshot();
    act(() => sdk.store.loadSnapshot({ ...snapshot, bots: snapshot.bots.slice(0, 1) }));
    expect(container.querySelectorAll("[data-bot-id]").length).toBe(1);
  });
});
