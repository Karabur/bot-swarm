import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ChatPane } from "../src/components/chat/ChatPane.js";
import { createTestSdk, renderWithSdk } from "./harness.js";

describe("ChatPane Telegram message tagging", () => {
  it("shows the sender name and Telegram source badge for messages from Telegram in group chat", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("group_chat_history", () => [
      {
        msg_id: "msg_tg_1",
        sender_kind: "user",
        sender_id: "telegram:42001",
        sender_name: "Alice (@alice)",
        body: "Please check [docs](https://example.com/spec)",
        created_at_ms: 1700000001000,
        mentions: [],
        source: "telegram",
        source_label: "Telegram",
      },
      {
        msg_id: "msg_local_1",
        sender_kind: "user",
        sender_id: "user",
        sender_name: "You",
        body: "Sounds good",
        created_at_ms: 1700000002000,
        mentions: [],
      },
    ]);

    renderWithSdk(<ChatPane mode="group" projectId="proj_alpha" />, sdk);

    expect(await screen.findByText("Alice (@alice)")).toBeTruthy();
    const tag = screen.getByTitle("Message from Telegram");
    expect(tag.textContent).toContain("Telegram");
    expect(tag.getAttribute("data-source-tag")).toBe("telegram");
    expect(screen.getByText("docs").getAttribute("href")).toBe("https://example.com/spec");
    expect(screen.getByText("Sounds good")).toBeTruthy();
  });
});
