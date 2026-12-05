import type { ReactNode } from "react";
import type { WorldBot } from "../../types.js";
import { botSlug } from "./mentions.js";

export interface MentionMenuProps {
  /** The Bots that match what the user typed after `@`. */
  bots: WorldBot[];
  onPick: (bot: WorldBot) => void;
}

/** The `@bot` autocomplete above the composer: one button for each Bot that matches. */
export function MentionMenu({ bots, onPick }: MentionMenuProps): ReactNode {
  if (bots.length === 0) return null;
  return (
    <div className="bs-autocomplete" data-testid="mention-autocomplete">
      {bots.map((bot) => (
        <button
          key={bot.id}
          type="button"
          className="bs-btn"
          data-mention-bot={bot.id}
          onClick={() => onPick(bot)}
        >
          @{botSlug(bot)} ({bot.name})
        </button>
      ))}
    </div>
  );
}
