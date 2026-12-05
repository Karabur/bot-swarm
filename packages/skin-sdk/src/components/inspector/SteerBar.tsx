import { useState, type ReactNode } from "react";

export interface SteerBarProps {
  /** Sends the instruction. Resolves to `true` when Core took it; then the input is cleared. */
  onSteer: (instruction: string) => Promise<boolean>;
}

/** One line to send a live instruction to a running session. */
export function SteerBar({ onSteer }: SteerBarProps): ReactNode {
  const [draft, setDraft] = useState("");

  async function send(): Promise<void> {
    const instruction = draft.trim();
    if (!instruction) return;
    if (await onSteer(instruction)) setDraft("");
  }

  return (
    <div className="bs-row">
      <input
        type="text"
        className="bs-input"
        placeholder="Send live steer instruction to running session..."
        data-field="steer-input"
        value={draft}
        onChange={(ev) => setDraft(ev.target.value)}
      />
      <button
        type="button"
        className="bs-btn bs-btn-primary"
        data-action="steer-session"
        onClick={() => void send()}
      >
        Steer
      </button>
    </div>
  );
}
