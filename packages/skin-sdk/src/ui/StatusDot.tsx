import type { ReactNode } from "react";

/** A small colored dot for a Bot, session or node state (`idle`, `working`, `failed`, …). */
export function StatusDot({ state }: { state: string }): ReactNode {
  return <span className={`bs-dot bs-dot-${state}`} />;
}
