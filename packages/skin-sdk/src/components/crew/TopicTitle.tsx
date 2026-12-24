import { useRef, useState, type ReactNode } from "react";
import { notifyBotChatsChanged } from "../../hooks/useBotChats.js";
import { useSkinClient } from "../../sdk-context.js";
import { errorMessage } from "../../utils/errors.js";
import type { Topic } from "./topics.js";

/**
 * The title of a topic. A click changes it: Enter or a click outside saves, Esc does not. An
 * empty title brings back the automatic one. Use `key={topic.sessionId}`.
 */
export function TopicTitle({
  topic,
  onError,
}: {
  topic: Topic;
  onError: (message: string | null) => void;
}): ReactNode {
  const client = useSkinClient();
  const [text, setText] = useState<string | null>(null);
  /** The saved title, until the list of topics has it. */
  const [saved, setSaved] = useState<{ over: string; title: string } | null>(null);
  const closed = useRef(false);
  const title = saved?.over === topic.title ? saved.title : topic.title;

  function close(save: boolean): void {
    // Enter closes the field, and the field then also loses the focus.
    if (closed.current) return;
    closed.current = true;
    const next = (text ?? "").trim();
    setText(null);
    if (!save || next === title) return;
    onError(null);
    if (next) setSaved({ over: topic.title, title: next });
    client.chat_rename({ session_id: topic.sessionId, title: next }).then(
      () => notifyBotChatsChanged(client, topic.botId),
      (err: unknown) => {
        setSaved(null);
        onError(`Cannot change the title: ${errorMessage(err)}`);
      },
    );
  }

  if (text !== null) {
    return (
      <input
        type="text"
        className="bs-topic-title-input"
        data-field="topic-title"
        aria-label="Title of the topic"
        autoFocus
        autoComplete="off"
        value={text}
        onFocus={(ev) => ev.currentTarget.select()}
        onChange={(ev) => setText(ev.target.value)}
        onBlur={() => close(true)}
        onKeyDown={(ev) => {
          if (ev.nativeEvent.isComposing) return;
          if (ev.key !== "Enter" && ev.key !== "Escape") return;
          ev.preventDefault();
          ev.stopPropagation();
          close(ev.key === "Enter");
        }}
      />
    );
  }
  return (
    <h3 className="bs-chat-heading">
      <button
        type="button"
        className="bs-topic-title"
        data-action="rename-topic"
        title={`${title} (click to change the title)`}
        onClick={() => {
          closed.current = false;
          setText(title);
        }}
      >
        {title}
      </button>
    </h3>
  );
}
