// Images in a direct chat: paste into the composer, thumbnails, `[image N]` tokens,
// limits, sending, Retry, and thumbnails of stored messages.
import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  MAX_IMAGE_BYTES,
  insertAtSelection,
  removeToken,
} from "../src/components/chat/attachments.js";
import type { ChatMessage } from "../src/types.js";
import { mountChat, settle, type MountedChat } from "./chat-fixture.js";
import { createTestSdk } from "./harness.js";

const DM = { mode: "dm", botId: "bot_main", projectId: "proj_acme" } as const;
const PNG_BYTES = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function png(name = "shot.png", bytes: Uint8Array<ArrayBuffer> = PNG_BYTES): File {
  return new File([bytes], name, { type: "image/png" });
}

/** A clipboard with these files and, optionally, plain text. */
function transfer(files: File[], text = ""): unknown {
  return {
    items: files.map((file) => ({ kind: "file", type: file.type, getAsFile: () => file })),
    files,
    types: files.length > 0 ? ["Files"] : ["text/plain"],
    getData: (type: string) => (type === "text/plain" ? text : ""),
  };
}

function paste(chat: MountedChat, files: File[], text = ""): void {
  fireEvent.paste(chat.input(), { clipboardData: transfer(files, text) });
}

function thumbLabels(chat: MountedChat): Array<string | null> {
  return Array.from(
    chat.container.querySelectorAll('[data-testid="composer-attachments"] [data-attachment-label]'),
  ).map((el) => el.getAttribute("data-attachment-label"));
}

function sendButton(chat: MountedChat): HTMLButtonElement {
  return chat.container.querySelector<HTMLButtonElement>('[data-action="send-chat"]')!;
}

function acceptingHost() {
  const sdk = createTestSdk();
  sdk.transport.onInvoke("chat_send_message", () => ({
    session_id: "sess_chat_1",
    final_state: "queued",
  }));
  return sdk;
}

describe("attachment helpers", () => {
  it("insert tokens in place of the selection, with spaces where they touch text", () => {
    expect(insertAtSelection("", 0, 0, "[image 1]")).toEqual({ text: "[image 1]", caret: 9 });
    expect(insertAtSelection("look at this", 8, 12, "[image 1]")).toEqual({
      text: "look at [image 1]",
      caret: 17,
    });
    expect(insertAtSelection("ab", 1, 1, "[image 2]")).toEqual({ text: "a [image 2] b", caret: 11 });
  });

  it("remove a token and one space next to it", () => {
    expect(removeToken("see [image 1] and [image 2]", "image 1")).toBe("see and [image 2]");
    expect(removeToken("see [image 2]", "image 2")).toBe("see");
    expect(removeToken("[image 3]", "image 3")).toBe("");
    expect(removeToken("no token", "image 1")).toBe("no token");
  });
});

describe("<ChatPane> images", () => {
  it("a pasted image gets a thumbnail and a token at the caret, replacing the selection", async () => {
    const chat = mountChat(acceptingHost(), DM);
    chat.type("compare this with that");
    chat.input().setSelectionRange(8, 12); // "this"
    paste(chat, [png()]);
    expect(chat.input().value).toBe("compare [image 1] with that");
    expect(chat.input().selectionStart).toBe(17);
    expect(thumbLabels(chat)).toEqual(["image 1"]);

    // The next image counts up and goes where the caret is now.
    chat.input().setSelectionRange(chat.input().value.length, chat.input().value.length);
    paste(chat, [png("b.png")]);
    expect(chat.input().value).toBe("compare [image 1] with that [image 2]");
    expect(thumbLabels(chat)).toEqual(["image 1", "image 2"]);
  });

  it("a text paste stays a text paste, also when the clipboard holds a picture of it", () => {
    const chat = mountChat(acceptingHost(), DM);
    paste(chat, [png()], "copied text");
    expect(thumbLabels(chat)).toEqual([]);
    paste(chat, [new File(["x"], "notes.pdf", { type: "application/pdf" })]);
    expect(thumbLabels(chat)).toEqual([]);
    expect(chat.container.querySelector('[data-testid="attachment-error"]')).toBeNull();
  });

  it("✕ removes the image and its token; an image whose token was deleted is still sent", async () => {
    const chat = mountChat(acceptingHost(), DM);
    paste(chat, [png("a.png"), png("b.png")]);
    expect(chat.input().value).toBe("[image 1] [image 2]");
    fireEvent.click(chat.container.querySelector('[aria-label="Remove [image 1]"]')!);
    expect(chat.input().value).toBe("[image 2]");
    expect(thumbLabels(chat)).toEqual(["image 2"]);

    // The user deletes the token by hand: the thumbnail decides, the image goes.
    chat.type("what is this?");
    fireEvent.click(sendButton(chat));
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(1));
    const sent = chat.callsOf("chat_send_message")[0]!;
    expect(sent.body).toBe("what is this?");
    expect(sent.attachments).toEqual([
      { mime: "image/png", bytes_base64: "iVBORw0KGgo=", name: "b.png", label: "image 2" },
    ]);
    expect(thumbLabels(chat)).toEqual([]);
  });

  it("an image alone can be sent, and the sent message shows its thumbnail at once", async () => {
    const chat = mountChat(acceptingHost(), DM);
    expect(sendButton(chat).disabled).toBe(true);
    paste(chat, [png()]);
    chat.type("");
    expect(sendButton(chat).disabled).toBe(false);
    fireEvent.click(sendButton(chat));
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(1));
    expect(chat.callsOf("chat_send_message")[0]).toMatchObject({ body: "", session_id: null });
    const shown = chat.container.querySelector('[data-sender-kind="user"] [data-testid="message-attachments"] img');
    expect(shown?.getAttribute("src")).toBe("data:image/png;base64,iVBORw0KGgo=");

    // A click shows it full size; Escape closes it.
    fireEvent.click(shown!.closest("button")!);
    expect(chat.container.querySelector('[data-testid="image-overlay"] img')).not.toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(chat.container.querySelector('[data-testid="image-overlay"]')).toBeNull();
  });

  it("refuses more than 8 images and images over 10 MiB, with a clear message", () => {
    const chat = mountChat(acceptingHost(), DM);
    paste(chat, Array.from({ length: 9 }, (_, i) => png(`${i}.png`)));
    expect(thumbLabels(chat)).toHaveLength(8);
    const error = () =>
      chat.container.querySelector('[data-testid="attachment-error"]')?.textContent ?? "";
    expect(error()).toContain("at most 8 images");

    const chat2 = mountChat(acceptingHost(), DM);
    const big = png("big.png", new Uint8Array(MAX_IMAGE_BYTES + 1));
    paste(chat2, [big]);
    expect(thumbLabels(chat2)).toEqual([]);
    expect(
      chat2.container.querySelector('[data-testid="attachment-error"]')?.textContent,
    ).toContain("big.png is larger than 10 MB");
  });

  it("Retry sends the images again", async () => {
    const sdk = createTestSdk();
    let attempts = 0;
    sdk.transport.onInvoke("chat_send_message", () => {
      attempts += 1;
      if (attempts === 1) throw new Error("host offline");
      return { session_id: "sess_chat_1", final_state: "queued" };
    });
    const chat = mountChat(sdk, DM);
    paste(chat, [png()]);
    fireEvent.click(sendButton(chat));
    const retry = await waitFor(() => {
      const button = chat.container.querySelector<HTMLButtonElement>('[data-action="retry-send"]');
      expect(button).not.toBeNull();
      return button!;
    });
    fireEvent.click(retry);
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(2));
    expect(chat.callsOf("chat_send_message")[1]!.attachments).toEqual([
      { mime: "image/png", bytes_base64: "iVBORw0KGgo=", name: "shot.png", label: "image 1" },
    ]);
  });

  it("images cannot steer a reply or start a Task, and a group chat takes none", async () => {
    const sdk = acceptingHost();
    const chat = mountChat(sdk, DM);
    paste(chat, [png()]);
    fireEvent.keyDown(chat.input(), { key: "Enter", metaKey: true });
    expect(
      chat.container.querySelector('[data-testid="attachment-error"]')?.textContent,
    ).toContain("background Task cannot take images");
    expect(chat.callsOf("session_spawn_task")).toHaveLength(0);

    const group = mountChat(createTestSdk(), { mode: "group", projectId: "proj_acme" });
    paste(group, [png()]);
    expect(thumbLabels(group)).toEqual([]);
  });

  it("stored messages show their images, read from the host for that session", async () => {
    const sdk = createTestSdk();
    const stored: ChatMessage = {
      msg_id: "ev_7",
      sender_kind: "user",
      sender_id: "user",
      sender_name: "You",
      body: "what is [image 1]?",
      created_at_ms: 1,
      attachments: [
        { id: "att_01jz0000000000000000000000", label: "image 1", mime: "image/png", size: 2048, name: "a.png" },
      ],
    };
    sdk.transport.onInvoke("chat_history", () => ({ session_id: "sess_chat_9", messages: [stored] }));
    sdk.transport.onInvoke("chat_attachment_get", () => ({
      mime: "image/png",
      data_url: "data:image/png;base64,AAAA",
      size: 3,
    }));
    const chat = mountChat(sdk, DM);
    await settle();
    await waitFor(() =>
      expect(
        chat.container.querySelector('[data-msg-id="ev_7"] [data-testid="message-attachments"] img')?.getAttribute("src"),
      ).toBe("data:image/png;base64,AAAA"),
    );
    expect(chat.callsOf("chat_attachment_get")[0]).toEqual({
      session_id: "sess_chat_9",
      attachment_id: "att_01jz0000000000000000000000",
    });
    // The token stays text.
    expect(chat.container.querySelector('[data-msg-id="ev_7"] .bs-msg-body')?.textContent).toContain(
      "what is [image 1]?",
    );
  });

  it("displays Markdown images and opens links in Bot messages", async () => {
    const sdk = createTestSdk();
    const botReply: ChatMessage = {
      msg_id: "ev_8",
      sender_kind: "bot",
      sender_id: "bot_main",
      sender_name: "Developer",
      body: "Here is the chart ![Chart](./out/chart.png) and [docs](https://example.com/docs).",
      created_at_ms: 2,
    };
    sdk.transport.onInvoke("chat_history", () => ({ session_id: "sess_chat_10", messages: [botReply] }));
    sdk.transport.onInvoke("chat_image_get", () => ({
      mime: "image/png",
      data_url: "data:image/png;base64,BBBB",
      size: 4,
    }));
    const chat = mountChat(sdk, DM);
    await settle();

    await waitFor(() =>
      expect(
        chat.container.querySelector('[data-msg-id="ev_8"] [data-testid="md-image"] img')?.getAttribute("src"),
      ).toBe("data:image/png;base64,BBBB"),
    );
    expect(chat.callsOf("chat_image_get")[0]).toEqual({
      path: "./out/chart.png",
      project_id: "proj_acme",
      session_id: "sess_chat_10",
    });

    const link = chat.container.querySelector('[data-msg-id="ev_8"] a[href="https://example.com/docs"]')!;
    fireEvent.click(link);
    expect(chat.callsOf("open_external_url")).toEqual([{ url: "https://example.com/docs" }]);
  });
});
