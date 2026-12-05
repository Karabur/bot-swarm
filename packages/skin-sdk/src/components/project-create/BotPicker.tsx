import type { ReactNode } from "react";
import type { BotId, WorldBot } from "../../types.js";

export interface BotPickerProps {
  bots: readonly WorldBot[];
  /** The ids of the ticked Bots. */
  chosen: ReadonlySet<BotId>;
  onToggle: (botId: BotId, checked: boolean) => void;
}

/** The "Bots" field: one checkbox for each Bot. */
export function BotPicker({ bots, chosen, onToggle }: BotPickerProps): ReactNode {
  return (
    <div className="bs-pc-field">
      <span className="bs-pc-label">Bots</span>
      {bots.length === 0 ? (
        <p className="bs-pc-hint">No Bots yet. You can add them later.</p>
      ) : (
        <div className="bs-pc-bots">
          {bots.map((bot) => (
            <label key={bot.id} className="bs-pc-bot">
              <input
                type="checkbox"
                data-bot-id={bot.id}
                checked={chosen.has(bot.id)}
                onChange={(ev) => onToggle(bot.id, ev.target.checked)}
              />
              <span>
                <span>{bot.name}</span>
                {bot.role && <span className="bs-pc-bot-role">{bot.role}</span>}
              </span>
            </label>
          ))}
        </div>
      )}
    </div>
  );
}
