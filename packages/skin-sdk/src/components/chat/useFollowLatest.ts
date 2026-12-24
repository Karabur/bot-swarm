import { useLayoutEffect, useRef, type RefObject } from "react";

/** The message list counts as "at the bottom" within this many pixels of it. */
const FOLLOW_LATEST_SLACK_PX = 16;

export interface FollowLatest {
  ref: RefObject<HTMLDivElement | null>;
  onScroll: () => void;
  follow: () => void;
  /** Stops at the message `msgId`. `false`: the list does not have it. */
  showMessage: (msgId: string) => boolean;
}

/**
 * Keeps the message list scrolled to the bottom while `following` is true.
 * Scrolling up pauses auto-follow until the user returns to the bottom or switches conversation.
 */
export function useFollowLatest(conversationKey: string, contentSignal: string): FollowLatest {
  const ref = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const shownKey = useRef(conversationKey);

  useLayoutEffect(() => {
    if (shownKey.current !== conversationKey) {
      shownKey.current = conversationKey;
      following.current = true;
    }
    const list = ref.current;
    if (list && following.current) list.scrollTop = list.scrollHeight;
  }, [conversationKey, contentSignal]);

  const onScroll = (): void => {
    const list = ref.current;
    if (!list) return;
    const fromBottom = list.scrollHeight - list.scrollTop - list.clientHeight;
    following.current = fromBottom <= FOLLOW_LATEST_SLACK_PX;
  };

  const follow = (): void => {
    following.current = true;
    const list = ref.current;
    if (list) list.scrollTop = list.scrollHeight;
  };

  const showMessage = (msgId: string): boolean => {
    const list = ref.current;
    const message = list?.querySelector(`[data-msg-id="${CSS.escape(msgId)}"]`);
    if (!list || !message) return false;
    following.current = false;
    // A message higher than the list shows its start.
    const fits = message.getBoundingClientRect().height < list.clientHeight;
    message.scrollIntoView({ block: fits ? "center" : "start" });
    return true;
  };

  return { ref, onScroll, follow, showMessage };
}
