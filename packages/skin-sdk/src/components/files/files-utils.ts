import type { IconName } from "../../utils/icons.js";

/** The built-in writable shared notes mount ID (`bs-runtime` `NOTES_MOUNT_ID`). */
export const PROJECT_NOTES_MOUNT_ID = "project_context";

const IMAGE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "bmp"]);
const DOC_EXTENSIONS = new Set(["md", "markdown", "mdx", "txt", "rst", "adoc", "org", "rtf"]);
const CODE_EXTENSIONS = new Set([
  "ts",
  "tsx",
  "mts",
  "cts",
  "js",
  "jsx",
  "mjs",
  "cjs",
  "rs",
  "py",
  "go",
  "rb",
  "java",
  "kt",
  "swift",
  "c",
  "h",
  "cpp",
  "hpp",
  "cs",
  "php",
  "sh",
  "bash",
  "zsh",
  "sql",
  "json",
  "jsonl",
  "toml",
  "yaml",
  "yml",
  "xml",
  "html",
  "htm",
  "css",
  "scss",
  "less",
  "graphql",
  "gql",
  "proto",
  "dockerfile",
  "makefile",
]);

function extensionOf(name: string): string {
  const lower = name.trim().toLowerCase();
  const dot = lower.lastIndexOf(".");
  if (dot <= 0 || dot === lower.length - 1) return lower;
  return lower.slice(dot + 1);
}

/** Icon representing a Project context mount kind. */
export function mountIcon(kind: string, mountId?: string): IconName {
  if (mountId === PROJECT_NOTES_MOUNT_ID) return "book-open";
  switch (kind) {
    case "local_dir":
      return "folder";
    case "ssh_dir":
      return "server";
    case "google_drive":
      return "cloud";
    case "linear":
      return "list-todo";
    case "plugin":
      return "plug";
    default:
      return "folder";
  }
}

/** Human-friendly short tag for a mount kind. */
export function mountKindLabel(kind: string, mountId?: string): string {
  if (mountId === PROJECT_NOTES_MOUNT_ID) return "Notes";
  switch (kind) {
    case "local_dir":
      return "Folder";
    case "ssh_dir":
      return "SSH";
    case "google_drive":
      return "Google Drive";
    case "linear":
      return "Linear";
    case "plugin":
      return "Connector";
    default:
      return kind;
  }
}

/** Icon representing a file or folder entry. */
export function entryIcon(name: string, isDir: boolean, mimeType?: string): IconName {
  if (isDir) return "folder";
  if (mimeType?.startsWith("image/")) return "file-image";
  if (mimeType === "text/markdown") return "file-text";
  const ext = extensionOf(name);
  if (IMAGE_EXTENSIONS.has(ext)) return "file-image";
  if (DOC_EXTENSIONS.has(ext)) return "file-text";
  if (CODE_EXTENSIONS.has(ext)) return "file-code";
  return "file";
}

/** Formats a byte count cleanly with compact units (`512 B`, `14 KB`, `1.8 MB`). */
export function formatFileSize(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes)) return "";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.ceil(bytes / 1024)} KB`;
  return `${bytes} B`;
}

/** Compact relative timestamp (`now`, `5m`, `2h`, `3d`, or short date). */
export function formatRecentTime(ms: number, now = Date.now()): string {
  const diff = Math.max(0, now - ms);
  const mins = Math.floor(diff / 60_000);
  if (mins < 1) return "now";
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 7) return `${days}d`;
  try {
    return new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });
  } catch {
    return "";
  }
}

const LANGUAGE_BY_EXT: Record<string, string> = {
  md: "Markdown",
  markdown: "Markdown",
  mdx: "MDX",
  ts: "TypeScript",
  tsx: "TSX",
  js: "JavaScript",
  jsx: "JSX",
  mjs: "JavaScript",
  rs: "Rust",
  py: "Python",
  go: "Go",
  json: "JSON",
  jsonl: "JSONL",
  toml: "TOML",
  yaml: "YAML",
  yml: "YAML",
  html: "HTML",
  htm: "HTML",
  css: "CSS",
  sql: "SQL",
  sh: "Shell",
  bash: "Shell",
  zsh: "Shell",
  xml: "XML",
  csv: "CSV",
  txt: "Plain text",
};

/** Short language label for the code/text viewer strip. */
export function languageLabel(name: string, mimeType: string): string {
  const ext = extensionOf(name);
  if (ext in LANGUAGE_BY_EXT) return LANGUAGE_BY_EXT[ext];
  if (mimeType === "text/markdown") return "Markdown";
  if (mimeType === "application/json") return "JSON";
  if (mimeType === "application/toml") return "TOML";
  if (mimeType === "text/yaml") return "YAML";
  return mimeType || "Text";
}

/** Splits a relative path into breadcrumb segments with cumulative subpaths. */
export function pathBreadcrumbs(path: string): Array<{ label: string; subpath: string }> {
  const parts = path.split("/").filter(Boolean);
  const out: Array<{ label: string; subpath: string }> = [];
  let acc = "";
  for (const part of parts) {
    acc = acc ? `${acc}/${part}` : part;
    out.push({ label: part, subpath: acc });
  }
  return out;
}

/** Parent folder path of a relative path (`"a/b/c"` -> `"a/b"`, `"a"` -> `""`). */
export function parentSubpath(subpath: string): string {
  const parts = subpath.split("/").filter(Boolean);
  parts.pop();
  return parts.join("/");
}

/**
 * Resolves a relative Markdown link (`./ux-rules.md`, `../README.md#section`) against the
 * current document URI (`local://<mount>/docs/arch.md` or `ssh://<mount>/docs/arch.md`).
 * Returns `null` when the link cannot be resolved inside the same mount.
 */
export function resolveRelativeFileUri(
  currentUri: string,
  mountId: string,
  href: string,
): string | null {
  const cleanHref = href.split("#")[0]?.split("?")[0]?.trim() ?? "";
  if (!cleanHref || cleanHref.startsWith("/") || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(cleanHref)) {
    return null;
  }
  let scheme: string | null = null;
  let rel = "";
  for (const prefix of [`local://${mountId}/`, `ssh://${mountId}/`]) {
    if (currentUri.startsWith(prefix)) {
      scheme = prefix;
      rel = currentUri.slice(prefix.length);
      break;
    }
  }
  if (!scheme) return null;

  const baseSegments = rel.split("/").filter(Boolean);
  baseSegments.pop(); // drop current file name

  const decoded = (() => {
    try {
      return decodeURIComponent(cleanHref);
    } catch {
      return cleanHref;
    }
  })();

  const stack = [...baseSegments];
  for (const seg of decoded.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (stack.length === 0) return null;
      stack.pop();
    } else {
      stack.push(seg);
    }
  }
  if (stack.length === 0) return null;
  return `${scheme}${stack.join("/")}`;
}

/** Normalizes a new shared note path, adding `.md` when no extension was typed. */
export function normalizeNewNotePath(raw: string): string | null {
  const cleaned = raw.trim().replace(/^\/+/, "").replace(/\/+/g, "/");
  if (!cleaned || cleaned.includes("..") || cleaned.endsWith("/")) return null;
  const last = cleaned.split("/").at(-1) ?? "";
  if (!last) return null;
  return last.includes(".") ? cleaned : `${cleaned}.md`;
}
