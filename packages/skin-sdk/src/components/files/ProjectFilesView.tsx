import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  ProjectFileContentView,
  ProjectFileEntry,
  ProjectFileMount,
  ProjectFileSearchHit,
  ProjectId,
  RecentFileView,
  SelectedProjectFile,
} from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { Markdown } from "../../ui/Markdown.js";
import { ProjectIcon, ProjectMark } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import {
  PROJECT_NOTES_MOUNT_ID,
  entryIcon,
  formatFileSize,
  formatRecentTime,
  languageLabel,
  mountIcon,
  mountKindLabel,
  normalizeNewNotePath,
  pathBreadcrumbs,
  resolveRelativeFileUri,
} from "./files-utils.js";
import "./files.css";

export interface ProjectFilesViewProps {
  projectId: ProjectId;
  /** File to open in the viewer (for example chosen from the Quick Nav popover). */
  selectedFile?: SelectedProjectFile | null;
  /** Resource mount to expand first (for example clicked from Project Details). */
  initialMountId?: string | null;
  /** Notifies the parent when the active file changes (supports future tabs and history). */
  onSelectFile?: (file: SelectedProjectFile | null) => void;
  /** Opens the Project's context mounts manager to connect folders, SSH, Drive, Linear. */
  onManageContext?: (projectId: ProjectId) => void;
  /** Inserts the active file's path/URI into the chat composer and returns to chat. */
  onInsertInChat?: (insertPath: string, file: SelectedProjectFile) => void;
  /** Opens a file belonging to another Project (when picking from global Recent files). */
  onOpenOtherProjectFile?: (projectId: ProjectId, file: SelectedProjectFile) => void;
}

interface FolderCacheEntry {
  items?: ProjectFileEntry[];
  loading: boolean;
  error?: string;
}

function folderKey(mountId: string, subpath: string): string {
  return `${mountId}::${subpath}`;
}

/**
 * The in-app Files space of a Project: a calm 2-pane browser and documentation viewer uniting
 * every connected resource (local folders, Shared Notes, SSH, Google Drive, Linear) without
 * leaving Bot Swarm or assuming a single Git repository.
 */
export function ProjectFilesView(props: ProjectFilesViewProps): ReactNode {
  return <ProjectFilesInner key={props.projectId} {...props} />;
}

function ProjectFilesInner(props: ProjectFilesViewProps): ReactNode {
  const { projectId, selectedFile, initialMountId } = props;
  const client = useSkinClient();
  const world = useWorld();
  const project = world.getProjects().find((p) => p.id === projectId);

  const [navOpen, setNavOpen] = useState(true);
  const [mounts, setMounts] = useState<ProjectFileMount[]>([]);
  const [notices, setNotices] = useState<string[]>([]);
  const [pendingTrust, setPendingTrust] = useState(false);
  const [mountsLoading, setMountsLoading] = useState(true);
  const [mountsError, setMountsError] = useState<string | null>(null);

  const [recentScope, setRecentScope] = useState<"project" | "all">("project");
  const [recentOpen, setRecentOpen] = useState(true);
  const [recent, setRecent] = useState<RecentFileView[]>([]);

  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [folders, setFolders] = useState<Record<string, FolderCacheEntry>>({});

  const [searchQuery, setSearchQuery] = useState("");
  const [searchHits, setSearchHits] = useState<ProjectFileSearchHit[]>([]);
  const [searchLoading, setSearchLoading] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [skippedRemote, setSkippedRemote] = useState(false);
  const [includeRemote, setIncludeRemote] = useState(false);

  const [activeSelection, setActiveSelection] = useState<SelectedProjectFile | null>(
    selectedFile ?? null,
  );
  const [fileView, setFileView] = useState<ProjectFileContentView | null>(null);
  const [fileLoading, setFileLoading] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [readNonce, setReadNonce] = useState(0);

  const [mdMode, setMdMode] = useState<"preview" | "source">("preview");
  const [wrapLines, setWrapLines] = useState(false);
  const [copied, setCopied] = useState(false);

  // Inline creation / editing for writable Shared Notes (`project_context`).
  const [creatingNote, setCreatingNote] = useState(false);
  const [newNoteName, setNewNoteName] = useState("");
  const [newNoteError, setNewNoteError] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [editDraft, setEditDraft] = useState("");
  const [savingNote, setSavingNote] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  const autoExpandedRef = useRef(false);
  // Avoid clobbering a freshly created note (and its active editor) with an immediate re-read.
  const skipNextReadUriRef = useRef<string | null>(null);

  // Sync externally requested file selection (e.g. from Quick Nav).
  useEffect(() => {
    if (selectedFile !== undefined) {
      setActiveSelection(selectedFile);
      setEditing(false);
    }
  }, [selectedFile]);

  const loadFolder = useCallback(
    (mountId: string, subpath: string, force = false): void => {
      const key = folderKey(mountId, subpath);
      setFolders((prev) => {
        const existing = prev[key];
        if (!force && (existing?.loading || existing?.items !== undefined)) return prev;
        return { ...prev, [key]: { items: existing?.items, loading: true } };
      });
      client
        .project_files_list({
          project_id: projectId,
          mount_id: mountId,
          subpath: subpath || null,
        })
        .then(
          (view) => {
            setFolders((prev) => ({
              ...prev,
              [key]: { items: view?.items ?? [], loading: false },
            }));
          },
          (err: unknown) => {
            setFolders((prev) => ({
              ...prev,
              [key]: { loading: false, error: errorMessage(err) },
            }));
          },
        );
    },
    [client, projectId],
  );

  const loadRecent = useCallback((): void => {
    client
      .project_files_recent({
        project_id: recentScope === "project" ? projectId : null,
        limit: 12,
      })
      .then(
        (items) => setRecent(items ?? []),
        () => setRecent([]),
      );
  }, [client, projectId, recentScope]);

  // Load connected mounts whenever the Project changes in World (e.g. after saving mounts).
  useEffect(() => {
    let cancelled = false;
    setMountsLoading(true);
    setMountsError(null);
    client.project_files_mounts({ project_id: projectId }).then(
      (view) => {
        if (cancelled) return;
        const list = view?.mounts ?? [];
        setMounts(list);
        setNotices(view?.notices ?? []);
        setPendingTrust(Boolean(view?.pending_config_trust));
        setMountsLoading(false);

        if (!autoExpandedRef.current && list.length > 0) {
          autoExpandedRef.current = true;
          const targetMount =
            list.find((m) => m.mount_id === activeSelection?.mount_id) ??
            list.find((m) => m.mount_id === initialMountId) ??
            list.find((m) => !m.remote) ??
            list[0];
          if (targetMount && (!targetMount.remote || targetMount.mount_id === initialMountId)) {
            const key = folderKey(targetMount.mount_id, "");
            setExpanded((prev) => ({ ...prev, [key]: true }));
            loadFolder(targetMount.mount_id, "");
          }
        }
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
  }, [client, projectId, project, initialMountId, activeSelection?.mount_id, loadFolder]);

  // Load recent files when scope or active file changes.
  useEffect(() => {
    loadRecent();
  }, [loadRecent]);

  // Read the active file whenever selection or refresh nonce changes.
  useEffect(() => {
    if (!activeSelection) {
      setFileView(null);
      setFileError(null);
      setFileLoading(false);
      return;
    }
    if (skipNextReadUriRef.current === activeSelection.uri) {
      skipNextReadUriRef.current = null;
      return;
    }
    let cancelled = false;
    setFileLoading(true);
    setFileError(null);
    setEditing(false);
    setSaveError(null);
    client
      .project_files_read({
        project_id: projectId,
        mount_id: activeSelection.mount_id,
        uri: activeSelection.uri,
        display_name: activeSelection.name ?? null,
        record_recent: true,
      })
      .then(
        (view) => {
          if (cancelled) return;
          setFileView(view);
          setFileLoading(false);
          setMdMode("preview");
          loadRecent();
        },
        (err: unknown) => {
          if (cancelled) return;
          setFileView(null);
          setFileError(errorMessage(err));
          setFileLoading(false);
        },
      );
    return () => {
      cancelled = true;
    };
  }, [client, projectId, activeSelection, readNonce, loadRecent]);

  // Debounced search across resources.
  const trimmedSearch = searchQuery.trim();
  useEffect(() => {
    setIncludeRemote(false);
  }, [trimmedSearch]);

  useEffect(() => {
    if (!trimmedSearch) {
      setSearchHits([]);
      setSearchError(null);
      setSearchLoading(false);
      setSkippedRemote(false);
      return;
    }
    let cancelled = false;
    setSearchLoading(true);
    setSearchError(null);
    const timer = window.setTimeout(() => {
      client
        .project_files_search({
          project_id: projectId,
          query: trimmedSearch,
          mount_id: null,
          include_remote: includeRemote,
          limit: 40,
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
    }, 180);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [client, projectId, trimmedSearch, includeRemote]);

  const projectNames = useMemo(() => {
    const map = new Map<ProjectId, string>();
    for (const p of world.getProjects()) map.set(p.id, p.name);
    return map;
  }, [world]);

  function selectFile(file: SelectedProjectFile): void {
    setActiveSelection(file);
    props.onSelectFile?.(file);
  }

  function openRecentItem(item: RecentFileView): void {
    const file: SelectedProjectFile = {
      mount_id: item.mount_id,
      uri: item.uri,
      name: item.name,
    };
    if (item.project_id !== projectId && props.onOpenOtherProjectFile) {
      props.onOpenOtherProjectFile(item.project_id, file);
      return;
    }
    selectFile(file);
  }

  function toggleFolder(mountId: string, subpath: string): void {
    const key = folderKey(mountId, subpath);
    const nextOpen = !expanded[key];
    setExpanded((prev) => ({ ...prev, [key]: nextOpen }));
    if (nextOpen) loadFolder(mountId, subpath);
  }

  function expandMount(mount: ProjectFileMount): void {
    const key = folderKey(mount.mount_id, "");
    setExpanded((prev) => ({ ...prev, [key]: true }));
    loadFolder(mount.mount_id, "");
    if (!navOpen) setNavOpen(true);
  }

  function handleRelativeLink(href: string): void {
    if (!fileView) return;
    const targetUri = resolveRelativeFileUri(fileView.uri, fileView.mount_id, href);
    if (!targetUri) return;
    selectFile({ mount_id: fileView.mount_id, uri: targetUri });
  }

  function copyPath(): void {
    if (!fileView) return;
    const text = fileView.insert_path;
    if (navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(text).then(() => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1600);
      });
    }
  }

  async function submitNewNote(ev: FormEvent<HTMLFormElement>): Promise<void> {
    ev.preventDefault();
    const relPath = normalizeNewNotePath(newNoteName);
    if (!relPath) {
      setNewNoteError("Enter a valid note path (e.g. specs/overview.md).");
      return;
    }
    setNewNoteError(null);
    const title = relPath
      .split("/")
      .at(-1)
      ?.replace(/\.md$/i, "")
      .replace(/[-_]+/g, " ");
    try {
      const saved = await client.project_files_write_note({
        project_id: projectId,
        relative_path: relPath,
        content: `# ${title || "Note"}\n\n`,
      });
      setCreatingNote(false);
      setNewNoteName("");
      const rootKey = folderKey(PROJECT_NOTES_MOUNT_ID, "");
      setExpanded((prev) => ({ ...prev, [rootKey]: true }));
      loadFolder(PROJECT_NOTES_MOUNT_ID, "", true);
      setFileView(saved);
      const sel: SelectedProjectFile = {
        mount_id: saved.mount_id,
        uri: saved.uri,
        name: saved.name,
      };
      skipNextReadUriRef.current = saved.uri;
      setActiveSelection(sel);
      props.onSelectFile?.(sel);
      setEditDraft(saved.content);
      setEditing(true);
      loadRecent();
    } catch (err) {
      setNewNoteError(errorMessage(err));
    }
  }

  async function saveNote(): Promise<void> {
    if (!fileView || !fileView.writable || savingNote) return;
    setSavingNote(true);
    setSaveError(null);
    try {
      const saved = await client.project_files_write_note({
        project_id: projectId,
        relative_path: fileView.display_path,
        content: editDraft,
      });
      setFileView(saved);
      setEditing(false);
      loadFolder(PROJECT_NOTES_MOUNT_ID, "", true);
      loadRecent();
    } catch (err) {
      setSaveError(errorMessage(err));
    } finally {
      setSavingNote(false);
    }
  }

  function onEditorKeyDown(ev: KeyboardEvent<HTMLTextAreaElement>): void {
    if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "s") {
      ev.preventDefault();
      void saveNote();
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      setEditing(false);
      setSaveError(null);
    }
  }

  function renderTreeItems(mount: ProjectFileMount, subpath: string, depth: number): ReactNode {
    const key = folderKey(mount.mount_id, subpath);
    const state = folders[key];
    if (!state || (state.loading && !state.items)) {
      return (
        <div
          className="bs-files-tree-msg"
          style={{ paddingLeft: `${12 + depth * 14}px` }}
        >
          Loading…
        </div>
      );
    }
    if (state.error) {
      return (
        <div
          className="bs-files-tree-error"
          role="alert"
          style={{ paddingLeft: `${12 + depth * 14}px` }}
        >
          {state.error}
        </div>
      );
    }
    const items = state.items ?? [];
    if (items.length === 0) {
      return (
        <div
          className="bs-files-tree-msg"
          style={{ paddingLeft: `${12 + depth * 14}px` }}
        >
          Empty
        </div>
      );
    }
    return items.map((entry) => {
      if (entry.is_dir) {
        const dirKey = folderKey(mount.mount_id, entry.rel_path);
        const isOpen = Boolean(expanded[dirKey]);
        return (
          <div key={entry.uri} className="bs-files-tree-node">
            <button
              type="button"
              className="bs-files-tree-row"
              data-tree-dir={entry.uri}
              aria-expanded={isOpen}
              style={{ paddingLeft: `${8 + depth * 14}px` }}
              onClick={() => toggleFolder(mount.mount_id, entry.rel_path)}
            >
              <Icon
                name={isOpen ? "chevron-down" : "chevron-right"}
                className="bs-icon bs-files-chevron"
              />
              <Icon name={isOpen ? "folder-open" : "folder"} className="bs-icon bs-files-item-icon" />
              <span className="bs-files-item-name">{entry.name}</span>
            </button>
            {isOpen && renderTreeItems(mount, entry.rel_path, depth + 1)}
          </div>
        );
      }
      const isSelected =
        activeSelection?.mount_id === entry.mount_id && activeSelection?.uri === entry.uri;
      return (
        <button
          key={entry.uri}
          type="button"
          className="bs-files-tree-row bs-files-tree-file"
          data-tree-file={entry.uri}
          data-selected={isSelected}
          aria-current={isSelected ? "true" : undefined}
          title={entry.rel_path || entry.name}
          style={{ paddingLeft: `${24 + depth * 14}px` }}
          onClick={() =>
            selectFile({ mount_id: entry.mount_id, uri: entry.uri, name: entry.name })
          }
        >
          <Icon name={entryIcon(entry.name, false)} className="bs-icon bs-files-item-icon" />
          <span className="bs-files-item-name">{entry.name}</span>
        </button>
      );
    });
  }

  const breadcrumbs = fileView ? pathBreadcrumbs(fileView.display_path) : [];

  return (
    <div className="bs-root bs-files-view" data-project-id={projectId}>
      {navOpen && (
        <aside className="bs-files-nav" aria-label="Project files navigation">
          <header className="bs-files-nav-head">
            <div className="bs-files-nav-title">
              <ProjectIcon project={project} />
              <span className="bs-files-nav-heading">Files</span>
            </div>
            {props.onManageContext && (
              <button
                type="button"
                className="bs-files-icon-btn"
                data-action="manage-project-context"
                title="Connect folder, SSH, Google Drive, or Linear"
                aria-label="Connect resource"
                onClick={() => props.onManageContext?.(projectId)}
              >
                <Icon name="plus" />
              </button>
            )}
          </header>

          <div className="bs-files-search-wrap">
            <Icon name="search" className="bs-icon bs-files-search-icon" />
            <input
              type="search"
              className="bs-files-search-input"
              placeholder="Search files…"
              aria-label="Search project files"
              data-field="files-search"
              autoComplete="off"
              spellCheck={false}
              value={searchQuery}
              onChange={(ev) => setSearchQuery(ev.target.value)}
            />
            {searchQuery && (
              <button
                type="button"
                className="bs-files-search-clear"
                aria-label="Clear search"
                onClick={() => setSearchQuery("")}
              >
                <Icon name="x" />
              </button>
            )}
          </div>

          <div className="bs-files-nav-scroll">
            {trimmedSearch ? (
              <div className="bs-files-search-results" data-testid="files-search-results">
                {searchLoading && <div className="bs-files-tree-msg">Searching…</div>}
                {searchError && (
                  <div className="bs-error" role="alert">
                    {searchError}
                  </div>
                )}
                {!searchLoading && searchHits.length === 0 && !searchError && (
                  <div className="bs-files-tree-msg">No matches for &ldquo;{trimmedSearch}&rdquo;.</div>
                )}
                {searchHits.map((hit) => {
                  const isSelected =
                    activeSelection?.mount_id === hit.mount_id &&
                    activeSelection?.uri === hit.uri;
                  return (
                    <button
                      key={`${hit.mount_id}:${hit.uri}`}
                      type="button"
                      className="bs-files-hit-row"
                      data-search-hit={hit.uri}
                      data-selected={isSelected}
                      onClick={() =>
                        selectFile({
                          mount_id: hit.mount_id,
                          uri: hit.uri,
                          name: hit.name,
                        })
                      }
                    >
                      <div className="bs-files-hit-head">
                        <Icon name={entryIcon(hit.name, false)} className="bs-icon bs-files-item-icon" />
                        <span className="bs-files-item-name">{hit.name}</span>
                      </div>
                      <span className="bs-files-hit-meta">
                        {hit.mount_label} · {hit.display_path}
                      </span>
                      {hit.snippet && <span className="bs-files-hit-snippet">{hit.snippet}</span>}
                    </button>
                  );
                })}
                {skippedRemote && !searchLoading && (
                  <button
                    type="button"
                    className="bs-quick-remote-btn"
                    data-action="files-search-remote"
                    onClick={() => setIncludeRemote(true)}
                  >
                    <Icon name="cloud" />
                    <span>Search remote resources</span>
                  </button>
                )}
              </div>
            ) : (
              <>
                <section className="bs-files-section" aria-label="Recent files">
                  <div className="bs-files-section-bar">
                    <button
                      type="button"
                      className="bs-files-section-toggle"
                      aria-expanded={recentOpen}
                      onClick={() => setRecentOpen(!recentOpen)}
                    >
                      <Icon
                        name={recentOpen ? "chevron-down" : "chevron-right"}
                        className="bs-icon bs-files-chevron"
                      />
                      <span className="bs-section-label">Recent</span>
                    </button>
                    <div className="bs-recent-scope" role="group" aria-label="Recent scope">
                      <button
                        type="button"
                        className="bs-recent-scope-btn"
                        data-files-recent-scope="project"
                        aria-pressed={recentScope === "project"}
                        onClick={() => setRecentScope("project")}
                      >
                        Project
                      </button>
                      <button
                        type="button"
                        className="bs-recent-scope-btn"
                        data-files-recent-scope="all"
                        aria-pressed={recentScope === "all"}
                        onClick={() => setRecentScope("all")}
                      >
                        All
                      </button>
                    </div>
                  </div>
                  {recentOpen && (
                    <div className="bs-files-recent-list">
                      {recent.length === 0 ? (
                        <div className="bs-files-tree-msg">No recent files yet.</div>
                      ) : (
                        recent.map((item) => {
                          const isSelected =
                            item.project_id === projectId &&
                            activeSelection?.mount_id === item.mount_id &&
                            activeSelection?.uri === item.uri;
                          return (
                            <button
                              key={`${item.project_id}:${item.mount_id}:${item.uri}`}
                              type="button"
                              className="bs-files-tree-row bs-files-recent-row"
                              data-recent-uri={item.uri}
                              data-selected={isSelected}
                              title={item.display_path}
                              onClick={() => openRecentItem(item)}
                            >
                              <Icon name={entryIcon(item.name, false)} className="bs-icon bs-files-item-icon" />
                              <span className="bs-files-recent-text">
                                <span className="bs-files-item-name">{item.name}</span>
                                {recentScope === "all" && item.project_id !== projectId && (
                                  <span className="bs-files-recent-proj">
                                    <ProjectMark projectId={item.project_id} />
                                    {projectNames.get(item.project_id) ?? item.project_id}
                                  </span>
                                )}
                              </span>
                              <span className="bs-quick-time">
                                {formatRecentTime(item.opened_at_ms)}
                              </span>
                            </button>
                          );
                        })
                      )}
                    </div>
                  )}
                </section>

                <section className="bs-files-section" aria-label="Connected resources">
                  <div className="bs-files-section-bar">
                    <span className="bs-section-label">Resources</span>
                  </div>
                  {mountsLoading && <div className="bs-files-tree-msg">Loading resources…</div>}
                  {mountsError && (
                    <div className="bs-error" role="alert">
                      {mountsError}
                    </div>
                  )}
                  {pendingTrust && notices.length > 0 && (
                    <div className="bs-banner">{notices[0]}</div>
                  )}
                  {!mountsLoading && !pendingTrust && mounts.length === 0 && (
                    <div className="bs-files-tree-msg">No resources connected yet.</div>
                  )}
                  {mounts.map((mount) => {
                    const rootKey = folderKey(mount.mount_id, "");
                    const isOpen = Boolean(expanded[rootKey]);
                    return (
                      <div
                        key={mount.mount_id}
                        className="bs-files-mount-group"
                        data-tree-mount={mount.mount_id}
                        data-mount-kind={mount.kind}
                      >
                        <div className="bs-files-mount-head">
                          <button
                            type="button"
                            className="bs-files-tree-row bs-files-mount-btn"
                            aria-expanded={isOpen}
                            title={mount.detail}
                            onClick={() => toggleFolder(mount.mount_id, "")}
                          >
                            <Icon
                              name={isOpen ? "chevron-down" : "chevron-right"}
                              className="bs-icon bs-files-chevron"
                            />
                            <Icon
                              name={mountIcon(mount.kind, mount.mount_id)}
                              className="bs-icon bs-files-mount-icon"
                            />
                            <span className="bs-files-mount-name">{mount.label}</span>
                          </button>
                          <div className="bs-files-mount-actions">
                            {mount.writable && (
                              <button
                                type="button"
                                className="bs-files-icon-btn"
                                data-action="new-note"
                                title="New shared note"
                                aria-label="New shared note"
                                onClick={() => {
                                  setCreatingNote((v) => !v);
                                  setNewNoteError(null);
                                }}
                              >
                                <Icon name="plus" />
                              </button>
                            )}
                            <button
                              type="button"
                              className="bs-files-icon-btn"
                              data-action="refresh-mount"
                              title={`Refresh ${mount.label}`}
                              aria-label={`Refresh ${mount.label}`}
                              onClick={() => {
                                setExpanded((prev) => ({ ...prev, [rootKey]: true }));
                                loadFolder(mount.mount_id, "", true);
                              }}
                            >
                              <Icon name="refresh-cw" />
                            </button>
                          </div>
                        </div>

                        {mount.writable && creatingNote && (
                          <form
                            className="bs-files-new-note"
                            onSubmit={(ev) => void submitNewNote(ev)}
                          >
                            <input
                              type="text"
                              className="bs-input"
                              placeholder="specs/overview.md"
                              aria-label="New note path"
                              data-field="new-note-path"
                              autoFocus
                              value={newNoteName}
                              onChange={(ev) => setNewNoteName(ev.target.value)}
                            />
                            <div className="bs-files-new-note-actions">
                              <button
                                type="submit"
                                className="bs-btn bs-btn-primary"
                                data-action="create-note"
                              >
                                Create
                              </button>
                              <button
                                type="button"
                                className="bs-btn"
                                onClick={() => {
                                  setCreatingNote(false);
                                  setNewNoteError(null);
                                }}
                              >
                                Cancel
                              </button>
                            </div>
                            {newNoteError && <div className="bs-error">{newNoteError}</div>}
                          </form>
                        )}

                        {isOpen && (
                          <div className="bs-files-mount-children">
                            {renderTreeItems(mount, "", 1)}
                          </div>
                        )}
                      </div>
                    );
                  })}

                  {!pendingTrust && notices.length > 0 && (
                    <div className="bs-files-notices">
                      {notices.map((notice, idx) => (
                        <div key={idx} className="bs-files-notice">
                          {notice}
                        </div>
                      ))}
                    </div>
                  )}
                </section>
              </>
            )}
          </div>
        </aside>
      )}

      <section className="bs-files-viewer" aria-label="File viewer">
        <header className="bs-files-topbar">
          <div className="bs-files-topbar-left">
            <button
              type="button"
              className="bs-files-icon-btn"
              data-action="toggle-files-nav"
              aria-pressed={navOpen}
              title={navOpen ? "Hide file tree" : "Show file tree"}
              aria-label={navOpen ? "Hide file tree" : "Show file tree"}
              onClick={() => setNavOpen(!navOpen)}
            >
              <Icon name="panel-left" />
            </button>
            {fileView ? (
              <div className="bs-files-crumbs" title={fileView.insert_path}>
                <Icon
                  name={mountIcon(fileView.mount_kind, fileView.mount_id)}
                  className="bs-icon bs-files-crumb-icon"
                />
                <span className="bs-files-crumb-mount">{fileView.mount_label}</span>
                {breadcrumbs.map((seg, idx) => (
                  <span key={seg.subpath} className="bs-files-crumb-part">
                    <span className="bs-files-crumb-sep" aria-hidden="true">
                      /
                    </span>
                    <span
                      className={
                        idx === breadcrumbs.length - 1
                          ? "bs-files-crumb-current"
                          : "bs-files-crumb-dir"
                      }
                    >
                      {seg.label}
                    </span>
                  </span>
                ))}
              </div>
            ) : (
              <span className="bs-files-topbar-title">
                {project ? `${project.name} · Files` : "Files"}
              </span>
            )}
          </div>

          {fileView && (
            <div className="bs-files-topbar-actions">
              {fileView.content_kind === "markdown" && !editing && (
                <div className="bs-files-mode-switch" role="group" aria-label="Markdown view">
                  <button
                    type="button"
                    className="bs-files-mode-btn"
                    data-view-mode="preview"
                    aria-pressed={mdMode === "preview"}
                    onClick={() => setMdMode("preview")}
                  >
                    <Icon name="eye" />
                    <span>Preview</span>
                  </button>
                  <button
                    type="button"
                    className="bs-files-mode-btn"
                    data-view-mode="source"
                    aria-pressed={mdMode === "source"}
                    onClick={() => setMdMode("source")}
                  >
                    <Icon name="code" />
                    <span>Source</span>
                  </button>
                </div>
              )}

              {fileView.writable && !editing && (
                <button
                  type="button"
                  className="bs-files-action-btn"
                  data-action="edit-note"
                  onClick={() => {
                    setEditDraft(fileView.content);
                    setEditing(true);
                    setSaveError(null);
                  }}
                >
                  <Icon name="pencil" />
                  <span>Edit</span>
                </button>
              )}

              {editing && (
                <>
                  <button
                    type="button"
                    className="bs-btn bs-btn-primary bs-with-icon"
                    data-action="save-note"
                    disabled={savingNote}
                    onClick={() => void saveNote()}
                  >
                    <Icon name="save" />
                    <span>{savingNote ? "Saving…" : "Save"}</span>
                  </button>
                  <button
                    type="button"
                    className="bs-btn"
                    data-action="cancel-edit-note"
                    onClick={() => {
                      setEditing(false);
                      setSaveError(null);
                    }}
                  >
                    Cancel
                  </button>
                </>
              )}

              {!editing && props.onInsertInChat && (
                <button
                  type="button"
                  className="bs-files-action-btn"
                  data-action="insert-in-chat"
                  title="Reference this file in chat"
                  onClick={() =>
                    props.onInsertInChat?.(fileView.insert_path, {
                      mount_id: fileView.mount_id,
                      uri: fileView.uri,
                      name: fileView.name,
                    })
                  }
                >
                  <Icon name="message-square" />
                  <span>Chat</span>
                </button>
              )}

              {!editing && (
                <button
                  type="button"
                  className="bs-files-action-btn"
                  data-action="copy-file-path"
                  title={`Copy ${fileView.insert_path}`}
                  onClick={copyPath}
                >
                  <Icon name={copied ? "check" : "copy"} />
                  <span>{copied ? "Copied" : "Copy path"}</span>
                </button>
              )}

              {!editing && (
                <button
                  type="button"
                  className="bs-files-icon-btn"
                  data-action="refresh-file"
                  title="Reload file"
                  aria-label="Reload file"
                  onClick={() => setReadNonce((n) => n + 1)}
                >
                  <Icon name="refresh-cw" />
                </button>
              )}
            </div>
          )}
        </header>

        <div className="bs-files-body">
          {fileLoading && <div className="bs-files-state">Loading file…</div>}
          {fileError && (
            <div className="bs-files-state">
              <div className="bs-error" role="alert">
                {fileError}
              </div>
            </div>
          )}

          {!fileLoading && !fileError && !fileView && (
            <FilesOverview
              projectName={project?.name ?? projectId}
              mounts={mounts}
              recent={recent}
              recentScope={recentScope}
              projectNames={projectNames}
              projectId={projectId}
              pendingTrust={pendingTrust}
              notices={notices}
              onChangeScope={setRecentScope}
              onSelectMount={expandMount}
              onSelectRecent={openRecentItem}
              onManageContext={props.onManageContext}
            />
          )}

          {!fileLoading && !fileError && fileView && editing && (
            <div className="bs-files-editor-wrap">
              {saveError && (
                <div className="bs-error" role="alert">
                  {saveError}
                </div>
              )}
              <textarea
                className="bs-files-editor"
                data-field="note-editor"
                aria-label={`Edit ${fileView.name}`}
                value={editDraft}
                onChange={(ev) => setEditDraft(ev.target.value)}
                onKeyDown={onEditorKeyDown}
              />
            </div>
          )}

          {!fileLoading && !fileError && fileView && !editing && (
            <>
              {fileView.truncated && (
                <div className="bs-files-truncation" role="status">
                  Showing the first 2 MB of this file ({formatFileSize(fileView.size_bytes)} total).
                </div>
              )}

              {fileView.content_kind === "markdown" && mdMode === "preview" && (
                <article className="bs-files-prose" data-testid="files-markdown-preview">
                  <Markdown
                    text={fileView.content}
                    onOpenLink={handleRelativeLink}
                    projectId={projectId}
                  />
                </article>
              )}

              {(fileView.content_kind === "text" ||
                (fileView.content_kind === "markdown" && mdMode === "source")) && (
                <CodeViewer
                  file={fileView}
                  wrapLines={wrapLines}
                  onToggleWrap={() => setWrapLines((w) => !w)}
                />
              )}

              {fileView.content_kind === "image" && fileView.data_url && (
                <div className="bs-files-image-stage" data-testid="files-image-preview">
                  <img
                    className="bs-files-image"
                    src={fileView.data_url}
                    alt={fileView.name}
                  />
                  <div className="bs-files-meta-strip">
                    <span>{fileView.name}</span>
                    <span>{fileView.mime_type}</span>
                    {fileView.size_bytes != null && (
                      <span>{formatFileSize(fileView.size_bytes)}</span>
                    )}
                  </div>
                </div>
              )}

              {fileView.content_kind === "binary" && (
                <div className="bs-files-binary-stage" data-testid="files-binary-preview">
                  <Icon name={entryIcon(fileView.name, false, fileView.mime_type)} className="bs-icon bs-files-binary-icon" />
                  <h3 className="bs-files-binary-name">{fileView.name}</h3>
                  <p className="bs-muted">
                    Binary file ({fileView.mime_type}
                    {fileView.size_bytes != null ? ` · ${formatFileSize(fileView.size_bytes)}` : ""}
                    ) cannot be displayed as text.
                  </p>
                  <code className="bs-files-binary-path">{fileView.insert_path}</code>
                </div>
              )}
            </>
          )}
        </div>
      </section>
    </div>
  );
}

function CodeViewer(props: {
  file: ProjectFileContentView;
  wrapLines: boolean;
  onToggleWrap: () => void;
}): ReactNode {
  const { file, wrapLines } = props;
  const lines = useMemo(() => file.content.split(/\r?\n/), [file.content]);
  return (
    <div className="bs-files-code-wrap" data-testid="files-code-viewer">
      <div className="bs-files-code-bar">
        <span className="bs-files-meta-strip">
          <span>{languageLabel(file.name, file.mime_type)}</span>
          <span>
            {lines.length} {lines.length === 1 ? "line" : "lines"}
          </span>
          {file.size_bytes != null && <span>{formatFileSize(file.size_bytes)}</span>}
        </span>
        <button
          type="button"
          className="bs-files-mode-btn"
          data-action="toggle-wrap"
          aria-pressed={wrapLines}
          onClick={props.onToggleWrap}
        >
          Wrap
        </button>
      </div>
      <div className="bs-files-code-scroll" data-wrap={wrapLines}>
        <table className="bs-files-code-table">
          <tbody>
            {lines.map((line, index) => (
              <tr key={index} className="bs-files-code-row">
                <td className="bs-files-code-ln" aria-hidden="true">
                  {index + 1}
                </td>
                <td className="bs-files-code-text">{line || "\n"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function FilesOverview(props: {
  projectName: string;
  projectId: ProjectId;
  mounts: ProjectFileMount[];
  recent: RecentFileView[];
  recentScope: "project" | "all";
  projectNames: Map<ProjectId, string>;
  pendingTrust: boolean;
  notices: string[];
  onChangeScope: (scope: "project" | "all") => void;
  onSelectMount: (mount: ProjectFileMount) => void;
  onSelectRecent: (item: RecentFileView) => void;
  onManageContext?: (projectId: ProjectId) => void;
}): ReactNode {
  return (
    <div className="bs-files-overview" data-testid="files-overview">
      <div className="bs-files-overview-head">
        <h2 className="bs-files-overview-title bs-with-icon">
          <ProjectMark projectId={props.projectId} />
          {props.projectName}
        </h2>
        <p className="bs-muted">
          Browse project documentation, folders, remote directories, and cloud docs without leaving
          Bot Swarm.
        </p>
      </div>

      {props.pendingTrust && props.notices.length > 0 && (
        <div className="bs-banner">{props.notices[0]}</div>
      )}

      {props.recent.length > 0 && (
        <section className="bs-files-overview-sec">
          <div className="bs-files-section-bar">
            <span className="bs-section-label">Recent files</span>
            <div className="bs-recent-scope" role="group" aria-label="Overview recent scope">
              <button
                type="button"
                className="bs-recent-scope-btn"
                aria-pressed={props.recentScope === "project"}
                onClick={() => props.onChangeScope("project")}
              >
                Project
              </button>
              <button
                type="button"
                className="bs-recent-scope-btn"
                aria-pressed={props.recentScope === "all"}
                onClick={() => props.onChangeScope("all")}
              >
                All
              </button>
            </div>
          </div>
          <div className="bs-files-overview-list">
            {props.recent.slice(0, 8).map((item) => (
              <button
                key={`${item.project_id}:${item.mount_id}:${item.uri}`}
                type="button"
                className="bs-files-overview-row"
                onClick={() => props.onSelectRecent(item)}
              >
                <Icon name={entryIcon(item.name, false)} className="bs-icon bs-files-item-icon" />
                <span className="bs-files-overview-name">{item.name}</span>
                <span className="bs-files-overview-detail">
                  {props.recentScope === "all" && item.project_id !== props.projectId && (
                    <>
                      <ProjectMark projectId={item.project_id} />
                      {`${props.projectNames.get(item.project_id) ?? item.project_id} · `}
                    </>
                  )}
                  {item.display_path}
                </span>
                <span className="bs-quick-time">{formatRecentTime(item.opened_at_ms)}</span>
              </button>
            ))}
          </div>
        </section>
      )}

      <section className="bs-files-overview-sec">
        <div className="bs-files-section-bar">
          <span className="bs-section-label">Connected resources</span>
          {props.onManageContext && (
            <button
              type="button"
              className="bs-popover-link"
              data-action="overview-connect-resource"
              onClick={() => props.onManageContext?.(props.projectId)}
            >
              Connect resource…
            </button>
          )}
        </div>
        {props.mounts.length === 0 ? (
          <div className="bs-muted">No connected resources yet.</div>
        ) : (
          <div className="bs-files-overview-list">
            {props.mounts.map((mount) => (
              <button
                key={mount.mount_id}
                type="button"
                className="bs-files-overview-row"
                data-overview-mount={mount.mount_id}
                onClick={() => props.onSelectMount(mount)}
              >
                <Icon
                  name={mountIcon(mount.kind, mount.mount_id)}
                  className="bs-icon bs-files-mount-icon"
                />
                <span className="bs-files-overview-name">{mount.label}</span>
                <span className="bs-files-overview-detail">{mount.detail}</span>
                <span className="bs-files-kind-tag">
                  {mountKindLabel(mount.kind, mount.mount_id)}
                </span>
              </button>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
