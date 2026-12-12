import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { pendingConfigTrustNotice } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { WorldProject } from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { IconNodeSvg } from "../../ui/Icon.js";
import { errorMessage } from "../../utils/errors.js";
import { searchLucideIcons, useLucideCatalog } from "../../utils/lucide-catalog.js";

/** Icons in one row of the grid (arrow keys move by this much up and down). */
export const ICON_GRID_COLUMNS = 8;
/** Icons shown at most; the search narrows the rest. */
export const ICON_GRID_LIMIT = 320;

/**
 * The icon picker of a Project: a search box over every Lucide icon and a grid of the matches.
 * The current icon comes first. A click (or Enter on the highlighted icon) saves the icon in
 * `project.toml` and closes the popover. "Use initial" removes the icon.
 */
export function ProjectIconPicker(props: {
  project: WorldProject;
  anchorRef: RefObject<HTMLElement | null>;
  onClose: () => void;
}): ReactNode {
  const { project, onClose } = props;
  const client = useSkinClient();
  const catalog = useLucideCatalog();
  const searchRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ kind: "error" | "warning"; text: string } | null>(null);

  useEffect(() => searchRef.current?.focus(), []);

  const found = catalog ? searchLucideIcons(catalog.icons, query) : [];
  // Without a search the current icon comes first, so the user sees what is set.
  const current = query.trim() ? undefined : found.find((icon) => icon.name === project.icon);
  const matches = current ? [current, ...found.filter((icon) => icon !== current)] : found;
  const shown = matches.slice(0, ICON_GRID_LIMIT);
  const activeIndex = Math.max(0, Math.min(active, shown.length - 1));

  async function save(icon: string | null): Promise<void> {
    if (busy) return;
    setBusy(true);
    setNote(null);
    try {
      const res = await client.project_set_icon({ project_id: project.id, icon });
      if (res.pending_config_trust) {
        setNote({ kind: "warning", text: pendingConfigTrustNotice(res) });
        return;
      }
      onClose();
    } catch (err) {
      setNote({ kind: "error", text: errorMessage(err) });
    } finally {
      setBusy(false);
    }
  }

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    const steps: Record<string, number> = {
      ArrowRight: 1,
      ArrowLeft: -1,
      ArrowDown: ICON_GRID_COLUMNS,
      ArrowUp: -ICON_GRID_COLUMNS,
    };
    const step = steps[ev.key];
    if (step !== undefined) {
      // Left and right move the caret while there is text to move in.
      if (Math.abs(step) === 1 && query) return;
      ev.preventDefault();
      setActive(Math.max(0, Math.min(shown.length - 1, activeIndex + step)));
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const icon = shown[activeIndex];
      if (icon) void save(icon.name);
    }
  }

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label={`Icon of ${project.name}`}
      className="bs-icon-picker"
      onClose={onClose}
    >
      <div className="bs-popover-head">
        <input
          ref={searchRef}
          type="text"
          className="bs-popover-search"
          placeholder="Search icons…"
          aria-label="Search icons"
          data-field="icon-search"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(ev) => {
            setQuery(ev.target.value);
            setActive(0);
          }}
          onKeyDown={onKeyDown}
        />
        {project.icon && (
          <button
            type="button"
            className="bs-popover-link"
            data-action="clear-project-icon"
            disabled={busy}
            onClick={() => void save(null)}
          >
            Use initial
          </button>
        )}
      </div>
      {!catalog && <div className="bs-popover-empty">Loading icons…</div>}
      {catalog && shown.length === 0 && <div className="bs-popover-empty">No icon matches.</div>}
      {shown.length > 0 && (
        <div className="bs-icon-grid" role="listbox" aria-label="Icons">
          {shown.map((icon, index) => (
            <button
              key={icon.name}
              type="button"
              role="option"
              className="bs-icon-cell"
              data-icon-name={icon.name}
              data-active={index === activeIndex}
              aria-selected={icon.name === project.icon}
              title={icon.name}
              aria-label={icon.name}
              disabled={busy}
              onMouseEnter={() => setActive(index)}
              onClick={() => void save(icon.name)}
            >
              <IconNodeSvg node={icon.node} />
            </button>
          ))}
        </div>
      )}
      {matches.length > shown.length && (
        <div className="bs-popover-foot">
          {matches.length - shown.length} more. Type to narrow the list.
        </div>
      )}
      {note && (
        <div className="bs-popover-note" role="status" data-kind={note.kind}>
          {note.text}
        </div>
      )}
    </AnchoredPopover>
  );
}
