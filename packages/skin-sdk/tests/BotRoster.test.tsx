import { fireEvent } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { BotRoster } from "../src/components/BotRoster.js";
import { createTestSdk, renderWithSdk } from "./harness.js";

describe("<BotRoster>", () => {
  it("lists the Project's Bots and marks selection for Bot vs group chat", () => {
    const sdk = createTestSdk();
    const view = renderWithSdk(
      <BotRoster projectId="proj_acme" selectedBotId="bot_main" />,
      sdk,
    );

    expect(
      view.container.querySelector('[data-bot-id="bot_main"]')?.getAttribute("data-selected"),
    ).toBe("true");
    expect(
      view.container.querySelector('[data-bot-id="bot_reviewer"]')?.getAttribute("data-selected"),
    ).toBe("false");

    view.rerender(<BotRoster projectId="proj_acme" selectedBotId="bot_main" groupActive />);
    expect(
      view.container.querySelector('[data-action="select-group-chat"]')?.getAttribute("data-selected"),
    ).toBe("true");
    expect(
      view.container.querySelector('[data-bot-id="bot_main"]')?.getAttribute("data-selected"),
    ).toBe("false");
  });

  it("reports Bot, group chat and edit clicks without bubbling edit into select", () => {
    const sdk = createTestSdk();
    const onSelectBot = vi.fn();
    const onSelectGroup = vi.fn();
    const onEditBot = vi.fn();
    const { container, getByRole } = renderWithSdk(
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

    fireEvent.click(getByRole("button", { name: "Edit Main" }));
    expect(onEditBot).toHaveBeenCalledWith("bot_main");
    expect(onSelectBot).toHaveBeenCalledTimes(1);
  });
});
