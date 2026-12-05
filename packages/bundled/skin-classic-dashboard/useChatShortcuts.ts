import { useEffect, useEffectEvent } from "react";

export interface ChatShortcuts {
  /** ⌘0: open the Project's group chat. */
  onGroupChat: () => void;
  /** ⌘1 to ⌘9: open the chat of the Bot at `index` (0 to 8). Return `false` when there is none. */
  onBotChat: (index: number) => boolean;
}

/** The global chat shortcuts of the dashboard: ⌘0 for the group chat, ⌘1 to ⌘9 for Bots. */
export function useChatShortcuts(shortcuts: ChatShortcuts): void {
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey) return;
    if (ev.key === "0") {
      ev.preventDefault();
      shortcuts.onGroupChat();
      return;
    }
    const index = Number(ev.key) - 1;
    if (index >= 0 && index < 9 && shortcuts.onBotChat(index)) ev.preventDefault();
  });

  useEffect(() => {
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
}
