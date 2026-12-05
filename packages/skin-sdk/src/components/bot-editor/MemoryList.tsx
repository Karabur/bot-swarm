import type { ReactNode } from "react";
import type { MemoryEntrySummary } from "../../types.js";

/** The recent files of a Bot's `memory/` folder, read-only. */
export function MemoryList({ entries }: { entries: MemoryEntrySummary[] }): ReactNode {
  if (entries.length === 0) return <div className="bs-muted">No memory files yet.</div>;
  return entries.map((entry) => (
    <div key={entry.file_name} className="bs-memory-item">
      <div className="bs-title">{entry.file_name}</div>
      <pre className="bs-md-pre">{entry.content}</pre>
    </div>
  ));
}
