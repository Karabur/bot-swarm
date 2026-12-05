import { useLayoutEffect, useRef, type RefObject } from "react";

/** The message list counts as "at the bottom" within this many pixels of it. */
const FOLLOW_LATEST_SLACK_PX = 16;

export interface FollowLatest {
  /** Goes on the element that scrolls. */
  ref: RefObject<HTMLDivElement | null>;
  /** Goes on the same element as its `onScroll`. */
  onScroll: () => void;
  /** Brings the latest message into view again, wherever the user scrolled to. */
  follow: () => void;
}

/**
 * The message list follows the latest message while it is at the bottom. When the user
 * scrolls up to read, it stays where it is until the user scrolls back to the bottom.
 * Another conversation (another `conversationKey`) opens at its latest message.
 */
export function useFollowLatest(conversationKey: string): FollowLatest {
  const ref = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const shownKey = useRef(conversationKey);

  // After every render: a new message or more streamed text makes the list longer.
  useLayoutEffect(() => {
    if (shownKey.current !== conversationKey) {
      shownKey.current = conversationKey;
      following.current = true;
    }
    const list = ref.current;
    if (list && following.current) list.scrollTop = list.scrollHeight;
  });

  const onScroll = (): void => {
    const list = ref.current;
    if (!list) return;
    const fromBottom = list.scrollHeight - list.scrollTop - list.clientHeight;
    following.current = fromBottom <= FOLLOW_LATEST_SLACK_PX;
  };

  const follow = (): void => {
    following.current = true;
  };

  return { ref, onScroll, follow };
}
