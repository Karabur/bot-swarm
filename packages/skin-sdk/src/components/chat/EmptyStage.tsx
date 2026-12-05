import type { ReactNode } from "react";
import { Icon } from "../../ui/Icon.js";

export interface EmptyStageProps {
  /** The Bot's name, or the channel's name with or without `#`. Its first letter is the monogram. */
  name: string;
  /** What the user can do here: "Ask Main anything". */
  title: string;
  /** The user chose a starter that is sent as a message. */
  onSend: (text: string) => void;
  /** The user chose a starter that runs as a background Task. */
  onSpawnTask: (brief: string) => void;
}

/** What a conversation without messages shows: who it is with, and two ways to start. */
export function EmptyStage({ name, title, onSend, onSpawnTask }: EmptyStageProps): ReactNode {
  const monogram = (name.replace(/^#\s*/, "")[0] ?? "B").toUpperCase();
  return (
    <div className="bs-empty-stage">
      <div className="bs-empty-monogram">{monogram}</div>
      <p className="bs-empty-title">{title}</p>
      <p className="bs-empty-sub">
        Press Enter to chat instantly, or ⌘Enter to spin off a parallel background task.
      </p>
      <div className="bs-starter-row">
        <button
          type="button"
          className="bs-starter-chip"
          onClick={() => onSend("Summarize the current project status and next priorities.")}
        >
          Summarize project status
        </button>
        <button
          type="button"
          className="bs-starter-chip bs-with-icon"
          onClick={() => onSpawnTask("Audit repository health and test coverage")}
        >
          <Icon name="zap" />
          Audit codebase in background task
        </button>
      </div>
    </div>
  );
}
