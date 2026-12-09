import { useEffect, type ReactNode } from "react";
import { Icon } from "../../ui/Icon.js";
import type { CommandMatch } from "./slash-commands.js";

export interface SlashCommandMenuProps {
  /** The `id` of the listbox (the textarea's `aria-controls`). */
  id: string;
  matches: CommandMatch[];
  /** Index of the highlighted row. */
  active: number;
  onHover: (index: number) => void;
  /** A row was clicked: the same as Enter on it. */
  onChoose: (index: number) => void;
}

/** The `id` of row `index` of the menu `menuId` (the textarea's `aria-activedescendant`). */
export function slashOptionId(menuId: string, index: number): string {
  return `${menuId}-opt-${index}`;
}

/** The name with the matched characters marked, the rest muted. */
function Name({ name, highlight }: { name: string; highlight: number[] }): ReactNode {
  const marked = new Set(highlight);
  const parts: Array<{ text: string; hit: boolean }> = [];
  for (let i = 0; i < name.length; i++) {
    const hit = marked.has(i);
    const last = parts.at(-1);
    if (last && last.hit === hit) last.text += name[i];
    else parts.push({ text: name[i]!, hit });
  }
  return (
    <span className="bs-slash-name">
      <span className="bs-slash-hit">/</span>
      {parts.map((part, i) => (
        <span key={i} className={part.hit ? "bs-slash-hit" : undefined}>
          {part.text}
        </span>
      ))}
    </span>
  );
}

/**
 * The `/` command popup above the composer: one row per matching command, the highlighted
 * one tinted. The keys are handled by the composer (the focus stays in the textarea).
 */
export function SlashCommandMenu(props: SlashCommandMenuProps): ReactNode {
  const { id, matches, active } = props;

  useEffect(() => {
    const row = document.getElementById(slashOptionId(id, active));
    row?.scrollIntoView?.({ block: "nearest" });
  }, [id, active]);

  return (
    <div
      id={id}
      className="bs-slash-menu"
      role="listbox"
      aria-label="Commands"
      data-testid="slash-menu"
    >
      {matches.map((match, index) => {
        const { command } = match;
        return (
          <div
            key={command.name}
            id={slashOptionId(id, index)}
            role="option"
            aria-selected={index === active}
            className="bs-slash-row"
            data-command={command.name}
            title={command.description}
            // Keep the focus in the textarea: a blur would close the menu before the click.
            onMouseDown={(ev) => ev.preventDefault()}
            onMouseEnter={() => props.onHover(index)}
            onClick={() => props.onChoose(index)}
          >
            <Name name={command.name} highlight={match.highlight} />
            {command.args_hint && <span className="bs-slash-args">{command.args_hint}</span>}
            <span className="bs-slash-desc">{command.description}</span>
            {command.badge && (
              <span className="bs-slash-badge bs-with-icon">
                <Icon name="plug" />
                {command.badge}
              </span>
            )}
          </div>
        );
      })}
    </div>
  );
}
