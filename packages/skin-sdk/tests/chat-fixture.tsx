// Shared set-up for the chat pane tests: mount a <ChatPane>, change its props, type and send.
import { act, fireEvent, type RenderResult } from "@testing-library/react";
import { ChatPane, type ChatPaneProps } from "../src/components/chat/ChatPane.js";
import { callsOf, renderWithSdk, type TestSdk } from "./harness.js";

export interface MountedChat extends RenderResult {
  /** Renders the same pane again with other props (another Bot, Project or mode). */
  setProps: (props: ChatPaneProps) => void;
  input: () => HTMLTextAreaElement;
  /** Puts `text` in the composer. */
  type: (text: string) => void;
  /** Puts `text` in the composer and clicks Send. */
  send: (text: string) => void;
  /** The ids of the messages on screen, in order. */
  messageIds: () => Array<string | null>;
  /** The arguments of each call of `cmd` so far. */
  callsOf: (cmd: string) => Array<Record<string, unknown> | undefined>;
}

export function mountChat(sdk: TestSdk, props: ChatPaneProps): MountedChat {
  const view = renderWithSdk(<ChatPane {...props} />, sdk);
  const { container } = view;
  const input = (): HTMLTextAreaElement =>
    container.querySelector<HTMLTextAreaElement>('[data-field="chat-input"]')!;
  const type = (text: string): void => {
    fireEvent.change(input(), { target: { value: text } });
  };
  return {
    ...view,
    setProps: (next) => view.rerender(<ChatPane {...next} />),
    input,
    type,
    send: (text) => {
      type(text);
      fireEvent.click(container.querySelector('[data-action="send-chat"]')!);
    },
    messageIds: () =>
      Array.from(container.querySelectorAll("[data-sender-kind]")).map((m) =>
        m.getAttribute("data-msg-id"),
      ),
    callsOf: (cmd) => callsOf(sdk, cmd),
  };
}

/** Lets the answers of the mock host arrive and the pane render them. */
export async function settle(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}
