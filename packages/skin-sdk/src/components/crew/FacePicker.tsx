import { useState, type ReactNode, type RefObject } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotFaceChoice, WorldBot } from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { FACE_PARTS, FaceDrawing, faceOf } from "../../ui/BotFace.js";
import { errorMessage } from "../../utils/errors.js";
import "./crew.css";

const PARTS: ReadonlyArray<{ part: keyof BotFaceChoice; label: string }> = [
  { part: "shape", label: "Shape" },
  { part: "look", label: "Look" },
  { part: "color", label: "Color" },
];

/**
 * Chooses the face of a Bot: its shape, look and color. Each choice shows the whole face, and
 * applies at once everywhere. "Default" brings back the face that the app draws.
 */
export function FacePicker(props: {
  bot: WorldBot;
  anchorRef: RefObject<HTMLElement | null>;
  onClose: () => void;
}): ReactNode {
  const { bot } = props;
  const world = useWorld();
  const [error, setError] = useState<string | null>(null);
  const chosen = world.getCrewSettings().faces[bot.id];
  const face = faceOf(bot, chosen);
  const lead = bot.coordinator === true;

  function choose(next: BotFaceChoice | null): void {
    setError(null);
    world.setFace(bot.id, next).catch((err: unknown) => setError(errorMessage(err)));
  }

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label={`Face of ${bot.name}`}
      className="bs-face-picker"
      placement="below"
      onClose={props.onClose}
    >
      {PARTS.map(({ part, label }) => {
        // The cap is the look of the coordinator: it has no other, and nobody else has it.
        if (part === "look" && lead) return null;
        const first = part === "shape" || lead ? 0 : 1;
        const choices = Array.from({ length: FACE_PARTS[part] - first }, (_, i) => i + first);
        return (
          <fieldset key={part} className="bs-face-row">
            <legend>{label}</legend>
            {choices.map((value) => (
              <label key={value} className="bs-face-option">
                <input
                  type="radio"
                  name={`face-${part}`}
                  data-face-choice={`${part}:${value}`}
                  aria-label={`${label} ${value - first + 1}`}
                  checked={face[part] === value}
                  onChange={() => choose({ ...face, [part]: value })}
                />
                <FaceDrawing face={{ ...face, [part]: value }} size={30} />
              </label>
            ))}
          </fieldset>
        );
      })}
      <div className="bs-face-foot">
        <button
          type="button"
          className="bs-popover-link"
          data-action="default-face"
          disabled={!chosen}
          onClick={() => choose(null)}
        >
          Default
        </button>
      </div>
      {error && (
        <div className="bs-popover-note" role="alert" data-kind="error">
          {error}
        </div>
      )}
    </AnchoredPopover>
  );
}
