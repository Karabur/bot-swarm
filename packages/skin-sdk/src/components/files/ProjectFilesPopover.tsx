import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  ProjectFileEntry,
  ProjectFileMount,
  ProjectFileSearchHit,
  ProjectId,
  RecentFileView,
  SelectedProjectFile,
} from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { Icon } from "../../ui/Icon.js";
import { ProjectMark } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import { entryIcon, formatFileSize, formatRecentTime, mountIcon } from "./files-utils.js";
import "./files.css";

export interface ProjectFilesPopoverProps {
  projectId: ProjectId;
  projectName: string;
  anchorRef: RefObject<HTMLElement | null>;
  /** Opens the full Files space in the main content area, optionally selecting `file`. */
  onOpenFiles: (projectId: ProjectId, file?: SelectedProjectFile) => void;
  /** Inserts a file's path/URI into the active chat input without leaving the current chat. */
  onInsertFilePath?: (insertPath: string, file: SelectedProjectFile, projectId: ProjectId) => void;
  /** Opens the Project's context mounts manager to connect more resources. */
  onManageContext?: (projectId: ProjectId) => void;
  onClose: () => void;
}

interface Crumb {
  mount: ProjectFileMount;
  /** Path passed to `project_files_list` (`""` for mount root). */
  subpath: string;
  label: string;
}

type QuickRow =
  | {
      kind: "recent";
      key: string;
      item: RecentFileView;
    }
  | {
      kind: "mount";
      key: string;
      mount: ProjectFileMount;
    }
  | {
      kind: "entry";
      key: string;
      mount: ProjectFileMount;
      entry: ProjectFileEntry;
    }
  | {
      kind: "hit";
      key: string;
      hit: ProjectFileSearchHit;
    };

/**
 * Quick file navigator anchored beside a Project's `Files` sidebar row. Lets the user browse
 * connected resources, jump to recent files (per-project or global), search across folders,
 * and either open a file in the in-app viewer or insert its path directly into the active chat
 * composer without leaving the current chat.
 */
export function ProjectFilesPopover(props: ProjectFilesPopoverProps): ReactNode {
  const { projectId, projectName } = props;
  const client = useSkinClient();
  const world = useWorld();
  const searchRef = useRef<HTMLInputElement>(null);

  const [query, setQuery] = useState("");
  const [recentScope, setRecentScope] = useState<"project" | "all">("project");
  const [mounts, setMounts] = useState<ProjectFileMount[]>([]);
  const [mountsNotice, setMountsNotice] = useState<string | null>(null);
  const [pendingTrust, setPendingTrust] = useState(false);
  const [mountsLoading, setMountsLoading] = useState(true);
  const [mountsError, setMountsError] = useState<string | null>(null);

  const [recent, setRecent] = useState<RecentFileView[]>([]);
  const [trail, setTrail] = useState<Crumb[]>([]);
  const [entries, setEntries] = useState<ProjectFileEntry[]>([]);
  const [entriesLoading, setEntriesLoading] = useState(false);
  const [entriesError, setEntriesError] = useState<string | null>(null);

  const [searchHits, setSearchHits] = useState<ProjectFileSearchHit[]>([]);
  const [searchLoading, setSearchLoading] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [skippedRemote, setSkippedRemote] = useState(false);
  const [includeRemote, setIncludeRemote] = useState(false);

  const [active, setActive] = useState(0);
  const currentCrumb = trail.at(-1);

  useEffect(() => {
    searchRef.current?.focus();
  }, []);

  // Load connected mounts of the Project.
  useEffect(() => {
    let cancelled = false;
    setMountsLoading(true);
    setMountsError(null);
    client.project_files_mounts({ project_id: projectId }).then(
      (view) => {
        if (cancelled) return;
        setMounts(view?.mounts ?? []);
        setPendingTrust(Boolean(view?.pending_config_trust));
        setMountsNotice(view?.notices?.at(0) ?? null);
        setMountsLoading(false);
      },
      (err: unknown) => {
        if (cancelled) return;
        setMountsError(errorMessage(err));
        setMountsLoading(false);
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, projectId]);

  // Load recent files (per-project or global).
  useEffect(() => {
    let cancelled = false;
    client
      .project_files_recent({
        project_id: recentScope === "project" ? projectId : null,
        limit: 8,
      })
      .then(
        (items) => {
          if (!cancelled) setRecent(items ?? []);
        },
        () => {
          if (!cancelled) setRecent([]);
        },
      );
    return () => {
      cancelled = true;
    };
  }, [client, projectId, recentScope]);

  // Load folder entries whenever the user drills into a mount/folder.
  useEffect(() => {
    if (!currentCrumb) {
      setEntries([]);
      setEntriesError(null);
      setEntriesLoading(false);
      return;
    }
    let cancelled = false;
    setEntriesLoading(true);
    setEntriesError(null);
    client
      .project_files_list({
        project_id: projectId,
        mount_id: currentCrumb.mount.mount_id,
        subpath: currentCrumb.subpath || null,
      })
      .then(
        (view) => {
          if (cancelled) return;
          setEntries(view?.items ?? []);
          setEntriesLoading(false);
        },
        (err: unknown) => {
          if (cancelled) return;
          setEntries([]);
          setEntriesError(errorMessage(err));
          setEntriesLoading(false);
        },
      );
    return () => {
      cancelled = true;
    };
  }, [client, projectId, currentCrumb]);

  // Reset includeRemote when the query changes.
  useEffect(() => {
    setIncludeRemote(false);
  }, [query, currentCrumb?.mount.mount_id]);

  // Debounced search across connected resources when typing at root (or inside a mount).
  const trimmedQuery = query.trim();
  useEffect(() => {
    if (!trimmedQuery) {
      setSearchHits([]);
      setSearchError(null);
      setSearchLoading(false);
      setSkippedRemote(false);
      return;
    }
    // Inside a remote mount, only run remote search when the user explicitly asks.
    if (currentCrumb?.mount.remote && !includeRemote) {
      setSearchHits([]);
      setSearchError(null);
      setSearchLoading(false);
      setSkippedRemote(true);
      return;
    }
    let cancelled = false;
    setSearchLoading(true);
    setSearchError(null);
    const timer = window.setTimeout(() => {
      client
        .project_files_search({
          project_id: projectId,
          query: trimmedQuery,
          mount_id: currentCrumb ? currentCrumb.mount.mount_id : null,
          include_remote: includeRemote || Boolean(currentCrumb?.mount.remote),
          limit: 20,
        })
        .then(
          (res) => {
            if (cancelled) return;
            setSearchHits(res?.hits ?? []);
            setSkippedRemote(Boolean(res?.skipped_remote));
            setSearchError(res?.errors?.length && !res.hits.length ? res.errors[0] : null);
            setSearchLoading(false);
          },
          (err: unknown) => {
            if (cancelled) return;
            setSearchHits([]);
            setSearchError(errorMessage(err));
            setSearchLoading(false);
          },
        );
    }, 150);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [client, projectId, trimmedQuery, currentCrumb, includeRemote]);

  const projectNames = useMemo(() => {
    const map = new Map<ProjectId, string>();
    for (const p of world.getProjects()) map.set(p.id, p.name);
    return map;
  }, [world]);

  const rows = useMemo<QuickRow[]>(() => {
    const q = trimmedQuery.toLowerCase();
    if (currentCrumb) {
      if (!q) {
        return entries.map((entry) => ({
          kind: "entry",
          key: `entry:${entry.uri}`,
          mount: currentCrumb.mount,
          entry,
        }));
      }
      const localMatches: QuickRow[] = entries
        .filter((e) => e.name.toLowerCase().includes(q))
        .map((entry) => ({
          kind: "entry",
          key: `entry:${entry.uri}`,
          mount: currentCrumb.mount,
          entry,
        }));
      const seen = new Set(localMatches.map((r) => (r.kind === "entry" ? r.entry.uri : "")));
      const deepHits: QuickRow[] = searchHits
        .filter((hit) => !seen.has(hit.uri))
        .map((hit) => ({
          kind: "hit",
          key: `hit:${hit.mount_id}:${hit.uri}`,
          hit,
        }));
      return [...localMatches, ...deepHits];
    }

    if (!q) {
      const recentRows: QuickRow[] = recent.map((item) => ({
        kind: "recent",
        key: `recent:${item.project_id}:${item.mount_id}:${item.uri}`,
        item,
      }));
      const mountRows: QuickRow[] = mounts.map((mount) => ({
        kind: "mount",
        key: `mount:${mount.mount_id}`,
        mount,
      }));
      return [...recentRows, ...mountRows];
    }

    const recentMatches: QuickRow[] = recent
      .filter(
        (item) =>
          item.name.toLowerCase().includes(q) || item.display_path.toLowerCase().includes(q),
      )
      .map((item) => ({
        kind: "recent",
        key: `recent:${item.project_id}:${item.mount_id}:${item.uri}`,
        item,
      }));
    const seenUris = new Set(recentMatches.map((r) => (r.kind === "recent" ? r.item.uri : "")));
    const hitRows: QuickRow[] = searchHits
      .filter((hit) => !seenUris.has(hit.uri))
      .map((hit) => ({
        kind: "hit",
        key: `hit:${hit.mount_id}:${hit.uri}`,
        hit,
      }));
    return [...recentMatches, ...hitRows];
  }, [trimmedQuery, currentCrumb, entries, recent, mounts, searchHits]);

  const activeIndex = rows.length === 0 ? -1 : Math.max(0, Math.min(active, rows.length - 1));

  function drillIntoMount(mount: ProjectFileMount): void {
    setTrail([{ mount, subpath: "", label: mount.label }]);
    setQuery("");
    setActive(0);
    searchRef.current?.focus();
  }

  function drillIntoFolder(mount: ProjectFileMount, entry: ProjectFileEntry): void {
    setTrail((prev) => [...prev, { mount, subpath: entry.rel_path, label: entry.name }]);
    setQuery("");
    setActive(0);
    searchRef.current?.focus();
  }

  function stepUp(): void {
    setTrail((prev) => prev.slice(0, -1));
    setQuery("");
    setActive(0);
    searchRef.current?.focus();
  }

  function openRow(row: QuickRow): void {
    switch (row.kind) {
      case "mount":
        drillIntoMount(row.mount);
        return;
      case "entry":
        if (row.entry.is_dir) {
          drillIntoFolder(row.mount, row.entry);
          return;
        }
        props.onClose();
        props.onOpenFiles(projectId, {
          mount_id: row.entry.mount_id,
          uri: row.entry.uri,
          name: row.entry.name,
        });
        return;
      case "recent":
        props.onClose();
        props.onOpenFiles(row.item.project_id, {
          mount_id: row.item.mount_id,
          uri: row.item.uri,
          name: row.item.name,
        });
        return;
      case "hit":
        props.onClose();
        props.onOpenFiles(projectId, {
          mount_id: row.hit.mount_id,
          uri: row.hit.uri,
          name: row.hit.name,
        });
        return;
    }
  }

  function insertRow(row: QuickRow): void {
    if (!props.onInsertFilePath) return;
    if (row.kind === "entry" && !row.entry.is_dir) {
      const file: SelectedProjectFile = {
        mount_id: row.entry.mount_id,
        uri: row.entry.uri,
        name: row.entry.name,
      };
      void client
        .project_files_record_recent({
          project_id: projectId,
          mount_id: row.entry.mount_id,
          uri: row.entry.uri,
          name: row.entry.name,
          display_path: row.entry.rel_path || row.entry.name,
          insert_path: row.entry.insert_path,
          mount_kind: row.mount.kind,
        })
        .catch(() => {});
      props.onClose();
      props.onInsertFilePath(row.entry.insert_path, file, projectId);
      return;
    }
    if (row.kind === "recent") {
      const file: SelectedProjectFile = {
        mount_id: row.item.mount_id,
        uri: row.item.uri,
        name: row.item.name,
      };
      void client
        .project_files_record_recent({
          project_id: row.item.project_id,
          mount_id: row.item.mount_id,
          uri: row.item.uri,
          name: row.item.name,
          display_path: row.item.display_path,
          insert_path: row.item.insert_path,
          mount_kind: row.item.mount_kind,
        })
        .catch(() => {});
      props.onClose();
      props.onInsertFilePath(row.item.insert_path, file, row.item.project_id);
      return;
    }
    if (row.kind === "hit") {
      const file: SelectedProjectFile = {
        mount_id: row.hit.mount_id,
        uri: row.hit.uri,
        name: row.hit.name,
      };
      void client
        .project_files_record_recent({
          project_id: projectId,
          mount_id: row.hit.mount_id,
          uri: row.hit.uri,
          name: row.hit.name,
          display_path: row.hit.display_path,
          insert_path: row.hit.insert_path,
          mount_kind: row.hit.mount_kind,
        })
        .catch(() => {});
      props.onClose();
      props.onInsertFilePath(row.hit.insert_path, file, projectId);
    }
  }

  function isInsertable(row: QuickRow): boolean {
    if (!props.onInsertFilePath) return false;
    if (row.kind === "mount") return false;
    if (row.kind === "entry" && row.entry.is_dir) return false;
    return true;
  }

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      if (rows.length === 0) return;
      const step = ev.key === "ArrowDown" ? 1 : rows.length - 1;
      setActive((Math.max(0, activeIndex) + step) % rows.length);
      return;
    }
    if (ev.key === "Enter") {
      ev.preventDefault();
      const row = rows[activeIndex];
      if (!row) return;
      if ((ev.shiftKey || ev.metaKey || ev.ctrlKey) && isInsertable(row)) {
        insertRow(row);
      } else {
        openRow(row);
      }
      return;
    }
    if (ev.key === "ArrowRight" && !query) {
      const row = rows[activeIndex];
      if (row && (row.kind === "mount" || (row.kind === "entry" && row.entry.is_dir))) {
        ev.preventDefault();
        openRow(row);
      }
      return;
    }
    if ((ev.key === "ArrowLeft" || ev.key === "Backspace") && !query && trail.length > 0) {
      ev.preventDefault();
      stepUp();
      return;
    }
    if (ev.key === "Escape" && query) {
      ev.preventDefault();
      ev.stopPropagation();
      setQuery("");
      setActive(0);
    }
  }

  const firstRecentIndex = rows.findIndex((r) => r.kind === "recent");
  const firstMountIndex = rows.findIndex((r) => r.kind === "mount");
  const firstHitIndex = rows.findIndex((r) => r.kind === "hit");

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label={`Quick browse files in ${projectName}`}
      className="bs-files-popover"
      onClose={props.onClose}
    >
      <div className="bs-popover-head">
        {trail.length > 0 && (
          <button
            type="button"
            className="bs-picker-back"
            data-action="quick-files-back"
            title="Up one level"
            aria-label="Up one level"
            onClick={stepUp}
          >
            <Icon name="chevron-left" />
          </button>
        )}
        <input
          ref={searchRef}
          type="text"
          className="bs-popover-search"
          placeholder={
            currentCrumb
              ? `Filter in ${currentCrumb.label}…`
              : `Search files in ${projectName}…`
          }
          aria-label={`Search files in ${projectName}`}
          data-field="quick-files-search"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(ev) => {
            setQuery(ev.target.value);
            setActive(0);
          }}
          onKeyDown={onKeyDown}
        />
        <button
          type="button"
          className="bs-picker-back"
          data-action="open-files-full"
          title={`Open Files view for ${projectName}`}
          aria-label={`Open Files view for ${projectName}`}
          onClick={() => {
            props.onClose();
            props.onOpenFiles(projectId);
          }}
        >
          <Icon name="arrow-up-right" />
        </button>
      </div>

      {trail.length > 0 && (
        <div className="bs-quick-crumb" data-testid="quick-files-crumb">
          <button
            type="button"
            className="bs-popover-link"
            onClick={() => {
              setTrail([]);
              setQuery("");
              setActive(0);
            }}
          >
            Resources
          </button>
          {trail.map((crumb, idx) => (
            <span key={`${crumb.mount.mount_id}:${crumb.subpath}`} className="bs-quick-crumb-seg">
              <span className="bs-quick-crumb-sep" aria-hidden="true">
                /
              </span>
              <button
                type="button"
                className="bs-popover-link"
                onClick={() => {
                  setTrail(trail.slice(0, idx + 1));
                  setQuery("");
                  setActive(0);
                }}
              >
                {crumb.label}
              </button>
            </span>
          ))}
        </div>
      )}

      {pendingTrust && mountsNotice && (
        <div className="bs-popover-note" data-kind="warning">
          {mountsNotice}
        </div>
      )}
      {mountsError && (
        <div className="bs-popover-note" data-kind="error">
          {mountsError}
        </div>
      )}
      {entriesError && (
        <div className="bs-popover-note" data-kind="error">
          {entriesError}
        </div>
      )}
      {searchError && (
        <div className="bs-popover-note" data-kind="error">
          {searchError}
        </div>
      )}

      <div className="bs-picker-list bs-quick-list" role="listbox" aria-label="Files and resources">
        {!currentCrumb && !trimmedQuery && firstRecentIndex === -1 && (
          <div className="bs-quick-section-head">
            <span className="bs-picker-heading">Recent</span>
            <RecentScopeSwitch scope={recentScope} onChange={setRecentScope} />
          </div>
        )}
        {!currentCrumb && !trimmedQuery && recent.length === 0 && (
          <div className="bs-quick-empty-inline">No recent files yet.</div>
        )}

        {rows.map((row, index) => {
          const isActive = index === activeIndex;
          const insertable = isInsertable(row);
          return (
            <div key={row.key}>
              {!currentCrumb && index === firstRecentIndex && (
                <div className="bs-quick-section-head">
                  <span className="bs-picker-heading">Recent</span>
                  {!trimmedQuery && (
                    <RecentScopeSwitch scope={recentScope} onChange={setRecentScope} />
                  )}
                </div>
              )}
              {!currentCrumb && index === firstMountIndex && (
                <div className="bs-quick-section-head">
                  <span className="bs-picker-heading">Resources</span>
                </div>
              )}
              {index === firstHitIndex && (
                <div className="bs-quick-section-head">
                  <span className="bs-picker-heading">Matches</span>
                </div>
              )}
              <div
                className="bs-quick-row-wrap"
                data-active={isActive}
                onMouseEnter={() => setActive(index)}
              >
                <button
                  type="button"
                  role="option"
                  className="bs-picker-row bs-quick-row"
                  data-active={isActive}
                  data-quick-kind={row.kind}
                  data-quick-mount={row.kind === "mount" ? row.mount.mount_id : undefined}
                  data-quick-uri={
                    row.kind === "entry"
                      ? row.entry.uri
                      : row.kind === "recent"
                        ? row.item.uri
                        : row.kind === "hit"
                          ? row.hit.uri
                          : undefined
                  }
                  aria-selected={isActive}
                  onClick={() => openRow(row)}
                >
                  {row.kind === "mount" && (
                    <>
                      <Icon name={mountIcon(row.mount.kind, row.mount.mount_id)} />
                      <span className="bs-quick-row-text">
                        <span className="bs-picker-label">{row.mount.label}</span>
                        <span className="bs-quick-row-sub">{row.mount.detail}</span>
                      </span>
                      <Icon name="chevron-right" className="bs-icon bs-picker-next" />
                    </>
                  )}
                  {row.kind === "entry" && (
                    <>
                      <Icon name={entryIcon(row.entry.name, row.entry.is_dir)} />
                      <span className="bs-quick-row-text">
                        <span className="bs-picker-label">{row.entry.name}</span>
                        {!row.entry.is_dir && row.entry.size_bytes != null && (
                          <span className="bs-quick-row-sub">
                            {formatFileSize(row.entry.size_bytes)}
                          </span>
                        )}
                      </span>
                      {row.entry.is_dir && (
                        <Icon name="chevron-right" className="bs-icon bs-picker-next" />
                      )}
                    </>
                  )}
                  {row.kind === "recent" && (
                    <>
                      <Icon name={entryIcon(row.item.name, false)} />
                      <span className="bs-quick-row-text">
                        <span className="bs-picker-label">{row.item.name}</span>
                        <span className="bs-quick-row-sub">
                          {recentScope === "all" && row.item.project_id !== projectId && (
                            <>
                              <ProjectMark projectId={row.item.project_id} />
                              {`${projectNames.get(row.item.project_id) ?? row.item.project_id} · `}
                            </>
                          )}
                          {row.item.display_path}
                        </span>
                      </span>
                      <span className="bs-quick-time">{formatRecentTime(row.item.opened_at_ms)}</span>
                    </>
                  )}
                  {row.kind === "hit" && (
                    <>
                      <Icon name={entryIcon(row.hit.name, false)} />
                      <span className="bs-quick-row-text">
                        <span className="bs-picker-label">{row.hit.name}</span>
                        <span className="bs-quick-row-sub">
                          {row.hit.mount_label} · {row.hit.display_path}
                        </span>
                      </span>
                    </>
                  )}
                </button>
                {insertable && (
                  <button
                    type="button"
                    className="bs-quick-insert-btn"
                    data-action="insert-file-path"
                    title="Insert path into chat (⇧↵)"
                    aria-label={`Insert path for ${
                      row.kind === "entry"
                        ? row.entry.name
                        : row.kind === "recent"
                          ? row.item.name
                          : row.kind === "hit"
                            ? row.hit.name
                            : ""
                    }`}
                    onClick={(ev) => {
                      ev.stopPropagation();
                      insertRow(row);
                    }}
                  >
                    <Icon name="corner-down-left" />
                  </button>
                )}
              </div>
            </div>
          );
        })}

        {(mountsLoading || entriesLoading || searchLoading) && (
          <div className="bs-popover-empty">Loading…</div>
        )}
        {!mountsLoading && !entriesLoading && !searchLoading && rows.length === 0 && (
          <div className="bs-popover-empty">
            {trimmedQuery
              ? "No matching files."
              : currentCrumb
                ? "This folder is empty."
                : "No resources connected yet."}
          </div>
        )}
        {trimmedQuery && skippedRemote && !searchLoading && (
          <button
            type="button"
            className="bs-quick-remote-btn"
            data-action="search-remote-sources"
            onClick={() => setIncludeRemote(true)}
          >
            <Icon name="cloud" />
            <span>Search remote resources (SSH, Drive, Linear)</span>
          </button>
        )}
      </div>

      <div className="bs-quick-footer">
        <span className="bs-quick-hint">
          {props.onInsertFilePath ? "↵ open · ⇧↵ insert path" : "↵ open"}
        </span>
        {props.onManageContext && (
          <button
            type="button"
            className="bs-popover-link"
            data-action="quick-manage-context"
            onClick={() => {
              props.onClose();
              props.onManageContext?.(projectId);
            }}
          >
            Connect…
          </button>
        )}
      </div>
    </AnchoredPopover>
  );
}

function RecentScopeSwitch(props: {
  scope: "project" | "all";
  onChange: (scope: "project" | "all") => void;
}): ReactNode {
  return (
    <div className="bs-recent-scope" role="group" aria-label="Recent files scope">
      <button
        type="button"
        className="bs-recent-scope-btn"
        data-recent-scope="project"
        aria-pressed={props.scope === "project"}
        onClick={() => props.onChange("project")}
      >
        Project
      </button>
      <button
        type="button"
        className="bs-recent-scope-btn"
        data-recent-scope="all"
        aria-pressed={props.scope === "all"}
        onClick={() => props.onChange("all")}
      >
        All
      </button>
    </div>
  );
}
