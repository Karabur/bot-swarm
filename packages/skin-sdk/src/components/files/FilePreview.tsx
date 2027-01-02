import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { useStoredState } from "../../hooks/useStoredState.js";
import { useSkinClient } from "../../sdk-context.js";
import type {
  ProjectFileContentView,
  ProjectId,
  ResolvedProjectFile,
  SelectedProjectFile,
} from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { ImageOverlay } from "../../ui/ImageOverlay.js";
import { Markdown } from "../../ui/Markdown.js";
import { errorMessage } from "../../utils/errors.js";
import {
  entryIcon,
  formatFileSize,
  languageLabel,
  pathBreadcrumbs,
  resolveRelativeFileUri,
} from "./files-utils.js";
import "./files.css";

export interface FilePreviewContentProps {
  projectId: ProjectId;
  file: ProjectFileContentView;
  mdMode: "preview" | "source";
  wrapLines: boolean;
  /** Optional 1-based line number to scroll to and highlight in the code viewer. */
  highlightLine?: number | null;
  onToggleWrap: () => void;
  onOpenRelativeLink?: (href: string) => void;
  onOpenFile?: (file: ResolvedProjectFile) => void;
  /** Compact spacing for side-panel previews. */
  compact?: boolean;
  /** Controlled full-size image lightbox state (optional; defaults to internal state). */
  zoomed?: boolean;
  onZoomChange?: (zoomed: boolean) => void;
}

/**
 * Shared viewer body for a loaded Project file: rendered Markdown, line-numbered code/text
 * (with optional line highlight), click-to-zoom images, and binary metadata.
 */
export function FilePreviewContent(props: FilePreviewContentProps): ReactNode {
  const { file, mdMode, wrapLines, highlightLine, compact } = props;
  const [localZoomed, setLocalZoomed] = useState(false);
  const zoomed = props.zoomed ?? localZoomed;
  const setZoomed = props.onZoomChange ?? setLocalZoomed;

  useEffect(() => {
    setLocalZoomed(false);
  }, [file.uri]);

  return (
    <>
      {file.truncated && (
        <div className="bs-files-truncation" role="status">
          Showing the first 2 MB of this file ({formatFileSize(file.size_bytes)} total).
        </div>
      )}

      {file.content_kind === "markdown" && mdMode === "preview" && (
        <article
          className={compact ? "bs-files-prose bs-files-prose-compact" : "bs-files-prose"}
          data-testid="files-markdown-preview"
        >
          <Markdown
            text={file.content}
            onOpenLink={props.onOpenRelativeLink}
            onOpenFile={props.onOpenFile}
            projectId={props.projectId}
          />
        </article>
      )}

      {(file.content_kind === "text" ||
        (file.content_kind === "markdown" && mdMode === "source")) && (
        <CodeViewer
          file={file}
          wrapLines={wrapLines}
          highlightLine={highlightLine}
          onToggleWrap={props.onToggleWrap}
        />
      )}

      {file.content_kind === "image" && file.data_url && (
        <div
          className={compact ? "bs-files-image-stage bs-files-image-stage-compact" : "bs-files-image-stage"}
          data-testid="files-image-preview"
        >
          <button
            type="button"
            className="bs-files-image-btn"
            data-testid="files-image-zoom"
            aria-label={`View ${file.name} full size`}
            title="Click to view full size"
            onClick={() => setZoomed(true)}
          >
            <img className="bs-files-image" src={file.data_url} alt={file.name} />
          </button>
          <div className="bs-files-meta-strip">
            <span>{file.name}</span>
            <span>{file.mime_type}</span>
            {file.size_bytes != null && <span>{formatFileSize(file.size_bytes)}</span>}
          </div>
          {zoomed && (
            <ImageOverlay
              src={file.data_url}
              alt={file.name}
              caption={file.display_path || file.name}
              onClose={() => setZoomed(false)}
            />
          )}
        </div>
      )}

      {file.content_kind === "binary" && (
        <div className="bs-files-binary-stage" data-testid="files-binary-preview">
          <Icon
            name={entryIcon(file.name, false, file.mime_type)}
            className="bs-icon bs-files-binary-icon"
          />
          <h3 className="bs-files-binary-name">{file.name}</h3>
          <p className="bs-muted">
            Binary file ({file.mime_type}
            {file.size_bytes != null ? ` · ${formatFileSize(file.size_bytes)}` : ""}) cannot be
            displayed as text.
          </p>
          <code className="bs-files-binary-path">{file.insert_path}</code>
        </div>
      )}
    </>
  );
}

function CodeViewer(props: {
  file: ProjectFileContentView;
  wrapLines: boolean;
  highlightLine?: number | null;
  onToggleWrap: () => void;
}): ReactNode {
  const { file, wrapLines, highlightLine } = props;
  const lines = useMemo(() => file.content.split(/\r?\n/), [file.content]);
  const highlightedRowRef = useRef<HTMLTableRowElement>(null);

  useEffect(() => {
    const row = highlightedRowRef.current;
    if (row && typeof row.scrollIntoView === "function") {
      row.scrollIntoView({ block: "center" });
    }
  }, [file.uri, highlightLine]);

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
            {lines.map((line, index) => {
              const lineNumber = index + 1;
              const isHighlighted = highlightLine != null && lineNumber === highlightLine;
              return (
                <tr
                  key={index}
                  ref={isHighlighted ? highlightedRowRef : undefined}
                  className="bs-files-code-row"
                  data-line={lineNumber}
                  data-highlighted={isHighlighted || undefined}
                >
                  <td className="bs-files-code-ln" aria-hidden="true">
                    {lineNumber}
                  </td>
                  <td className="bs-files-code-text">{line || "\n"}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

export interface FilePreviewProps {
  projectId: ProjectId;
  file: SelectedProjectFile;
  /** Optional 1-based line number to highlight and scroll to in text/code previews. */
  line?: number | null;
  /** Called when the user clicks another file link inside a previewed Markdown document. */
  onOpenFile?: (file: SelectedProjectFile, line?: number | null) => void;
  /** Opens the current file in the full Project Files view. */
  onOpenInFiles?: (file: SelectedProjectFile) => void;
}

/**
 * Self-contained in-app preview for one Project file (image, Markdown, code/text, or binary),
 * designed for the right side panel beside a conversation or a preview dialog.
 */
export function FilePreview(props: FilePreviewProps): ReactNode {
  const { projectId, file, line } = props;
  const client = useSkinClient();
  const [wrapLines, setWrapLines] = useStoredState<boolean>("bs-file-preview-wrap", false);
  const [fileView, setFileView] = useState<ProjectFileContentView | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [readNonce, setReadNonce] = useState(0);
  const [mdMode, setMdMode] = useState<"preview" | "source">("preview");
  const [copied, setCopied] = useState(false);
  const [zoomed, setZoomed] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setZoomed(false);
    client
      .project_files_read({
        project_id: projectId,
        mount_id: file.mount_id,
        uri: file.uri,
        display_name: file.name ?? null,
        record_recent: true,
      })
      .then(
        (view) => {
          if (cancelled) return;
          setFileView(view);
          setLoading(false);
          setMdMode(line != null && view.content_kind === "markdown" ? "source" : "preview");
        },
        (err: unknown) => {
          if (cancelled) return;
          setFileView(null);
          setError(errorMessage(err));
          setLoading(false);
        },
      );
    return () => {
      cancelled = true;
    };
  }, [client, projectId, file.mount_id, file.uri, file.name, readNonce, line]);

  function copyPath(): void {
    if (!fileView) return;
    if (navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(fileView.insert_path).then(() => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1600);
      });
    }
  }

  function handleRelativeLink(href: string): void {
    if (!fileView || !props.onOpenFile) return;
    const targetUri = resolveRelativeFileUri(fileView.uri, fileView.mount_id, href);
    if (!targetUri) return;
    props.onOpenFile({ mount_id: fileView.mount_id, uri: targetUri });
  }

  function handleResolvedFile(resolved: ResolvedProjectFile): void {
    props.onOpenFile?.(
      { mount_id: resolved.mount_id, uri: resolved.uri, name: resolved.name },
      resolved.line,
    );
  }

  const breadcrumbs = fileView ? pathBreadcrumbs(fileView.display_path) : [];
  const currentSelected: SelectedProjectFile = fileView
    ? { mount_id: fileView.mount_id, uri: fileView.uri, name: fileView.name }
    : file;

  return (
    <div
      className="bs-root bs-file-preview"
      data-testid="file-preview"
      data-project-id={projectId}
      data-file-uri={file.uri}
    >
      <header className="bs-file-preview-bar">
        <div className="bs-files-crumbs" title={fileView?.insert_path ?? file.uri}>
          <Icon
            name={entryIcon(fileView?.name ?? file.name ?? file.uri, false, fileView?.mime_type)}
            className="bs-icon bs-files-crumb-icon"
          />
          {breadcrumbs.length > 0 ? (
            breadcrumbs.map((seg, idx) => (
              <span key={seg.subpath} className="bs-files-crumb-part">
                {idx > 0 && (
                  <span className="bs-files-crumb-sep" aria-hidden="true">
                    /
                  </span>
                )}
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
            ))
          ) : (
            <span className="bs-files-crumb-current">{file.name ?? file.uri}</span>
          )}
        </div>

        {fileView && (
          <div className="bs-file-preview-actions">
            {fileView.content_kind === "markdown" && (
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

            {fileView.content_kind === "image" && fileView.data_url && (
              <button
                type="button"
                className="bs-files-icon-btn"
                data-action="zoom-preview-image"
                title="View full size"
                aria-label="View full size"
                onClick={() => setZoomed(true)}
              >
                <Icon name="maximize-2" />
              </button>
            )}

            <button
              type="button"
              className="bs-files-icon-btn"
              data-action="copy-preview-path"
              title={copied ? "Copied" : `Copy ${fileView.insert_path}`}
              aria-label={copied ? "Copied path" : "Copy file path"}
              onClick={copyPath}
            >
              <Icon name={copied ? "check" : "copy"} />
            </button>

            {props.onOpenInFiles && (
              <button
                type="button"
                className="bs-files-icon-btn"
                data-action="open-in-files"
                title="Open in Files"
                aria-label="Open in Files"
                onClick={() => props.onOpenInFiles?.(currentSelected)}
              >
                <Icon name="arrow-up-right" />
              </button>
            )}

            <button
              type="button"
              className="bs-files-icon-btn"
              data-action="refresh-preview"
              title="Reload file"
              aria-label="Reload file"
              onClick={() => setReadNonce((n) => n + 1)}
            >
              <Icon name="refresh-cw" />
            </button>
          </div>
        )}
      </header>

      <div className="bs-files-body">
        {loading && <div className="bs-files-state">Loading file…</div>}
        {error && (
          <div className="bs-files-state">
            <div className="bs-error" role="alert">
              {error}
            </div>
          </div>
        )}
        {!loading && !error && fileView && (
          <FilePreviewContent
            projectId={projectId}
            file={fileView}
            mdMode={mdMode}
            wrapLines={wrapLines}
            highlightLine={line}
            onToggleWrap={() => setWrapLines((w) => !w)}
            onOpenRelativeLink={props.onOpenFile ? handleRelativeLink : undefined}
            onOpenFile={props.onOpenFile ? handleResolvedFile : undefined}
            compact
            zoomed={zoomed}
            onZoomChange={setZoomed}
          />
        )}
      </div>
    </div>
  );
}

export interface FilePreviewDialogProps {
  projectId: ProjectId;
  file: SelectedProjectFile;
  line?: number | null;
  onOpenFile?: (file: SelectedProjectFile, line?: number | null) => void;
  onClose: () => void;
}

/**
 * In-app modal preview used by `<ChatPane>` when the host skin does not render a side panel
 * via `onOpenFile`. Escape, close button, or clicking the backdrop dismisses it.
 */
export function FilePreviewDialog(props: FilePreviewDialogProps): ReactNode {
  useEffect(() => {
    const onKey = (ev: KeyboardEvent): void => {
      if (ev.key === "Escape") {
        ev.stopPropagation();
        props.onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [props.onClose]);

  if (typeof document === "undefined") return null;

  return createPortal(
    <div
      className="bs-file-preview-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={`File preview: ${props.file.name ?? props.file.uri}`}
      data-testid="file-preview-dialog"
      onClick={(ev) => {
        if (ev.target === ev.currentTarget) props.onClose();
      }}
    >
      <div className="bs-file-preview-modal">
        <div className="bs-file-preview-modal-head">
          <span className="bs-file-preview-modal-title">File preview</span>
          <button
            type="button"
            className="bs-files-icon-btn"
            data-action="close-file-preview"
            title="Close preview"
            aria-label="Close preview"
            onClick={props.onClose}
          >
            <Icon name="x" />
          </button>
        </div>
        <FilePreview
          projectId={props.projectId}
          file={props.file}
          line={props.line}
          onOpenFile={props.onOpenFile}
        />
      </div>
    </div>,
    document.body,
  );
}
