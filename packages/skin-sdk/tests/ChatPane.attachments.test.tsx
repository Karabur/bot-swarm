// Images in a direct chat: paste into the composer, thumbnails, inline `image N` refs,
// click-to-preview on refs and thumbnails, limits, sending, Retry, and stored messages.
import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  MAX_IMAGE_BYTES,
  insertAtSelection,
  removeToken,
  tokenizeImageRefs,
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

  it("tokenizes only attached image references", () => {
    expect(tokenizeImageRefs("check [image 1] and [image 2]", new Set(["image 1"]))).toEqual([
      { kind: "text", text: "check ", start: 0, end: 6 },
      { kind: "image", label: "image 1", raw: "[image 1]", start: 6, end: 15 },
      { kind: "text", text: " and [image 2]", start: 15, end: 29 },
    ]);
  });
});

describe("<ChatPane> images", () => {
  it("a pasted image gets a thumbnail and an inline ref without braces at the caret, replacing selection", async () => {
    const chat = mountChat(acceptingHost(), DM);
    chat.type("compare this with that");
    chat.select(8, 12); // "this"
    paste(chat, [png()]);
    expect(chat.value()).toBe("compare [image 1] with that");
    expect(chat.text()).toBe("compare image 1 with that");
    const chip1 = chat.input().querySelector<HTMLElement>('[data-image-ref="image 1"]');
    expect(chip1).not.toBeNull();
    expect(chip1?.textContent).toBe("image 1");
    expect(thumbLabels(chat)).toEqual(["image 1"]);
    expect(
      chat.container.querySelector('[data-testid="composer-attachments"] .bs-composer-thumb-label')
        ?.textContent,
    ).toBe("image 1");

    // The next image counts up and goes where the caret is now.
    chat.select(chat.value().length, chat.value().length);
    paste(chat, [png("b.png")]);
    expect(chat.value()).toBe("compare [image 1] with that [image 2]");
    expect(chat.text()).toBe("compare image 1 with that image 2");
    expect(thumbLabels(chat)).toEqual(["image 1", "image 2"]);
  });

  it("clicking the pasted image thumbnail or its inline text ref opens the image preview", async () => {
    const chat = mountChat(acceptingHost(), DM);
    chat.type("what is ");
    paste(chat, [png("screen.png")]);

    const thumbImg = chat.container.querySelector<HTMLImageElement>(
      '[data-testid="composer-attachments"] img',
    )!;
    const expectedSrc = thumbImg.getAttribute("src");
    expect(expectedSrc).toBeTruthy();

    // Click inline ref in composer text -> opens preview overlay.
    const ref = chat.input().querySelector<HTMLElement>('[data-image-ref="image 1"]')!;
    expect(ref.textContent).toBe("image 1");
    fireEvent.click(ref);
    await waitFor(() =>
      expect(document.body.querySelector('[data-testid="image-overlay"] img')?.getAttribute("src")).toBe(
        expectedSrc,
      ),
    );
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();

    // Click pasted image thumbnail -> opens preview overlay; click overlay closes it.
    const thumbBtn = chat.container.querySelector<HTMLButtonElement>(
      '[data-testid="composer-attachments"] [data-action="preview-attachment"]',
    )!;
    fireEvent.click(thumbBtn);
    await waitFor(() =>
      expect(document.body.querySelector('[data-testid="image-overlay"] img')?.getAttribute("src")).toBe(
        expectedSrc,
      ),
    );
    fireEvent.click(document.body.querySelector('[data-testid="image-overlay"]')!);
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();
  });

  it("Backspace right after an inline image ref deletes the whole ref while keeping the attachment", () => {
    const chat = mountChat(acceptingHost(), DM);
    chat.type("check ");
    paste(chat, [png("a.png")]);
    expect(chat.value()).toBe("check [image 1]");
    fireEvent.keyDown(chat.input(), { key: "Backspace" });
    expect(chat.value()).toBe("check ");
    expect(chat.input().querySelector('[data-image-ref]')).toBeNull();
    expect(thumbLabels(chat)).toEqual(["image 1"]);
  });

  it("a text paste stays a text paste, also when the clipboard holds a picture of it", () => {
    const chat = mountChat(acceptingHost(), DM);
    paste(chat, [png()], "copied text");
    expect(thumbLabels(chat)).toEqual([]);
    expect(chat.value()).toBe("copied text");
    paste(chat, [new File(["x"], "notes.pdf", { type: "application/pdf" })]);
    expect(thumbLabels(chat)).toEqual([]);
    expect(chat.container.querySelector('[data-testid="attachment-error"]')).toBeNull();
  });

  it("✕ removes the image and its token; an image whose token was deleted is still sent", async () => {
    const chat = mountChat(acceptingHost(), DM);
    paste(chat, [png("a.png"), png("b.png")]);
    expect(chat.value()).toBe("[image 1] [image 2]");
    fireEvent.click(chat.container.querySelector('[aria-label="Remove image 1"]')!);
    expect(chat.value()).toBe("[image 2]");
    expect(chat.text()).toBe("image 2");
    expect(thumbLabels(chat)).toEqual(["image 2"]);
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();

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
    expect(document.body.querySelector('[data-testid="image-overlay"] img')).not.toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();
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

  it("stored messages show clickable image refs without braces and open image preview on click", async () => {
    const sdk = createTestSdk();
    const stored: ChatMessage = {
      msg_id: "ev_7",
      sender_kind: "user",
      sender_id: "user",
      sender_name: "You",
      body: "what is [image 1]? compare with `[image 1]` and [image 9]",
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

    // Matched ref is rendered without braces as a clickable button; code and unmatched refs stay literal.
    const body = chat.container.querySelector('[data-msg-id="ev_7"] .bs-msg-body')!;
    const refButtons = body.querySelectorAll<HTMLButtonElement>('button[data-image-ref]');
    expect(refButtons).toHaveLength(1);
    expect(refButtons[0]?.textContent).toBe("image 1");
    expect(body.querySelector("code")?.textContent).toBe("[image 1]");
    expect(body.textContent).toContain("and [image 9]");

    // Clicking the inline ref opens the image preview overlay.
    fireEvent.click(refButtons[0]!);
    await waitFor(() =>
      expect(document.body.querySelector('[data-testid="image-overlay"] img')?.getAttribute("src")).toBe(
        "data:image/png;base64,AAAA",
      ),
    );
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();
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

  it("opens an in-app file preview dialog when clicking a resolved project file path in ChatPane", async () => {
    const sdk = createTestSdk();
    const botReply: ChatMessage = {
      msg_id: "ev_9",
      sender_kind: "bot",
      sender_id: "bot_main",
      sender_name: "Developer",
      body: "Check `docs/concept/demo1_plain_forest_key_v2.png` and `src/lib.rs:2`.",
      created_at_ms: 3,
    };
    sdk.transport.onInvoke("chat_history", () => ({ session_id: "sess_chat_10", messages: [botReply] }));
    sdk.transport.onInvoke("project_files_resolve", (args) => {
      const paths = (args?.paths as string[]) ?? [];
      return paths.flatMap((query): Array<{
        query: string;
        mount_id: string;
        uri: string;
        name: string;
        display_path: string;
        insert_path: string;
        line: number | null;
      }> => {
        if (query === "docs/concept/demo1_plain_forest_key_v2.png") {
          return [
            {
              query,
              mount_id: "local_dir",
              uri: "local://local_dir/docs/concept/demo1_plain_forest_key_v2.png",
              name: "demo1_plain_forest_key_v2.png",
              display_path: "docs/concept/demo1_plain_forest_key_v2.png",
              insert_path: "/repo/docs/concept/demo1_plain_forest_key_v2.png",
              line: null,
            },
          ];
        }
        if (query === "src/lib.rs:2") {
          return [
            {
              query,
              mount_id: "local_dir",
              uri: "local://local_dir/src/lib.rs",
              name: "lib.rs",
              display_path: "src/lib.rs",
              insert_path: "/repo/src/lib.rs",
              line: 2,
            },
          ];
        }
        return [];
      });
    });
    sdk.transport.onInvoke("project_files_read", (args) => {
      if (args?.uri === "local://local_dir/docs/concept/demo1_plain_forest_key_v2.png") {
        return {
          project_id: "proj_acme",
          mount_id: "local_dir",
          mount_kind: "local_dir",
          mount_label: "repo",
          uri: "local://local_dir/docs/concept/demo1_plain_forest_key_v2.png",
          name: "demo1_plain_forest_key_v2.png",
          display_path: "docs/concept/demo1_plain_forest_key_v2.png",
          insert_path: "/repo/docs/concept/demo1_plain_forest_key_v2.png",
          writable: false,
          mime_type: "image/png",
          content_kind: "image",
          content: "",
          data_url: "data:image/png;base64,CCCC",
          size_bytes: 4096,
          total_lines: 0,
          truncated: false,
        };
      }
      return {
        project_id: "proj_acme",
        mount_id: "local_dir",
        mount_kind: "local_dir",
        mount_label: "repo",
        uri: "local://local_dir/src/lib.rs",
        name: "lib.rs",
        display_path: "src/lib.rs",
        insert_path: "/repo/src/lib.rs",
        writable: false,
        mime_type: "text/x-rust",
        content_kind: "text",
        content: "fn a() {}\nfn b() {}\n",
        data_url: null,
        size_bytes: 20,
        total_lines: 2,
        truncated: false,
      };
    });

    const chat = mountChat(sdk, DM);
    await settle();

    const pngBtn = await waitFor(() => {
      const el = chat.container.querySelector(
        '[data-msg-id="ev_9"] button[data-file-path="docs/concept/demo1_plain_forest_key_v2.png"]',
      );
      expect(el).not.toBeNull();
      return el!;
    });

    fireEvent.click(pngBtn);
    await waitFor(() =>
      expect(
        document.body.querySelector('[data-testid="file-preview-dialog"] [data-testid="files-image-preview"] img')?.getAttribute("src"),
      ).toBe("data:image/png;base64,CCCC"),
    );

    // Escape closes the modal preview.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.body.querySelector('[data-testid="file-preview-dialog"]')).toBeNull();

    // Clicking a path with `:2` highlights line 2 in the code viewer.
    const rsBtn = chat.container.querySelector('[data-msg-id="ev_9"] button[data-file-path="src/lib.rs"]')!;
    fireEvent.click(rsBtn);
    await waitFor(() =>
      expect(
        document.body.querySelector('[data-testid="file-preview-dialog"] tr[data-line="2"]')?.getAttribute("data-highlighted"),
      ).toBe("true"),
    );
  });
});
