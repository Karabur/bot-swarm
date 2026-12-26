import {
  createElement,
  useEffect,
  useState,
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import type { SkinSdkClient } from "../ipc.js";
import { useOptionalSkinClient } from "../sdk-context.js";
import type { ProjectId, SessionId } from "../types.js";

/** Renders the mention `@name` (without the `@`); `key` is its React key. */
export type RenderMention = (name: string, key: string) => ReactNode;

export interface MarkdownProps {
  text: string;
  renderMention?: RenderMention;
  /** Called when the user clicks a relative (non-http) Markdown link, e.g. `./ux-rules.md`. */
  onOpenLink?: (href: string) => void;
  /**
   * Called when the user clicks an external (`http:`, `https:`, `mailto:`) link.
   * Default: asks Core to open the link in the OS default browser via `open_external_url` when
   * rendered inside `<SkinProvider>`.
   */
  onOpenExternalLink?: (url: string) => void;
  /**
   * Resolves a local Markdown image source (`/abs/path.png`, `file:///…`, `./chart.png`) to a
   * displayable URL (such as a `data:` URL). Default: `chat_image_get` when inside `<SkinProvider>`.
   */
  resolveImage?: (src: string) => Promise<string>;
  /** Project context used to resolve relative local Markdown image paths. */
  projectId?: ProjectId | null;
  /** Session context used to resolve session-scoped local Markdown image paths. */
  sessionId?: SessionId | null;
}

interface MarkdownRenderContext {
  mention?: RenderMention;
  onOpenLink?: (href: string) => void;
  onOpenExternalLink?: (url: string) => void;
  resolveImage?: (src: string) => Promise<string>;
  projectId?: ProjectId | null;
  sessionId?: SessionId | null;
}

/** Local images already read from Core, as `data:` URLs (small LRU cache per window). */
const loadedLocalImages = new Map<string, Promise<string>>();
const MAX_CACHED_LOCAL_IMAGES = 32;

function loadLocalImage(
  client: SkinSdkClient,
  path: string,
  projectId?: ProjectId | null,
  sessionId?: SessionId | null,
): Promise<string> {
  const key = `${projectId ?? ""}\0${sessionId ?? ""}\0${path}`;
  const cached = loadedLocalImages.get(key);
  if (cached) return cached;
  const request = client
    .chat_image_get({
      path,
      project_id: projectId ?? null,
      session_id: sessionId ?? null,
    })
    .then((data) => data.data_url);
  request.catch(() => loadedLocalImages.delete(key));
  loadedLocalImages.set(key, request);
  while (loadedLocalImages.size > MAX_CACHED_LOCAL_IMAGES) {
    const oldest = loadedLocalImages.keys().next().value;
    if (oldest === undefined) break;
    loadedLocalImages.delete(oldest);
  }
  return request;
}

/**
 * Markdown as React elements. No raw HTML is ever inserted: every piece of text is a React
 * text node, links accept only safe external URLs (or relative doc links via `onOpenLink`),
 * and images render only from `![alt](src)` syntax, so raw tags such as `<script>` or
 * `<img onerror=...>` show as text.
 *
 * Supported: fenced code blocks (```lang), ATX headings (`#` to `######`), blockquotes (`> `),
 * horizontal rules (`---`), inline `code`, **bold**, *italic*, bullet lists (`- ` / `* `),
 * numbered lists (`1. ` / `1) `), pipe tables, `http(s)://` and `mailto:` links (Markdown,
 * `<url>`, and bare URLs), relative document links via `onOpenLink`, and Markdown images
 * (`![alt](url-or-path)` and `[![alt](img)](link)`).
 *
 * With `renderMention`, each `@name` in plain text (not in code) becomes what it returns.
 */
export function Markdown({
  text,
  renderMention,
  onOpenLink,
  onOpenExternalLink,
  resolveImage,
  projectId,
  sessionId,
}: MarkdownProps): ReactNode {
  const ctx: MarkdownRenderContext = {
    mention: renderMention,
    onOpenLink,
    onOpenExternalLink,
    resolveImage,
    projectId,
    sessionId,
  };
  return parseBlocks(text).map((block, index) => (
    <Block key={index} block={block} ctx={ctx} />
  ));
}

/**
 * `@name` after the start of the text, a space or an opening mark: the same rule as the
 * mention parser of Core, so an email address is no mention.
 */
const MENTION = /(^|[\s(\[{"',;:])@([A-Za-z0-9_-]+)/g;

const BARE_URL = /\bhttps?:\/\/[^\s<>]+/g;

type CellAlign = "left" | "center" | "right" | null;

type MdBlock =
  | { type: "paragraph"; text: string }
  | { type: "heading"; level: number; text: string }
  | { type: "quote"; text: string }
  | { type: "hr" }
  | { type: "code"; lang: string; text: string }
  | { type: "list"; ordered: boolean; start: number; items: string[] }
  | { type: "table"; header: string[]; aligns: CellAlign[]; rows: string[][] };

const FENCE = "```";

/** Splits markdown source into blocks. */
function parseBlocks(raw: string): MdBlock[] {
  const lines = raw.replace(/\r\n/g, "\n").split("\n");
  const blocks: MdBlock[] = [];
  let paragraph: string[] = [];
  let list: Extract<MdBlock, { type: "list" }> | null = null;

  const flushParagraph = (): void => {
    if (paragraph.length > 0) blocks.push({ type: "paragraph", text: paragraph.join("\n") });
    paragraph = [];
  };
  const flushList = (): void => {
    if (list) blocks.push(list);
    list = null;
  };
  const flush = (): void => {
    flushParagraph();
    flushList();
  };
  const pushListItem = (ordered: boolean, text: string, start = 1): void => {
    flushParagraph();
    if (list && list.ordered !== ordered) flushList();
    list ??= { type: "list", ordered, start, items: [] };
    list.items.push(text);
  };

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];

    if (line.trimStart().startsWith(FENCE)) {
      flush();
      const lang = line.trimStart().slice(FENCE.length).trim();
      const code: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trimStart().startsWith(FENCE)) {
        code.push(lines[i]);
        i += 1;
      }
      blocks.push({ type: "code", lang, text: code.join("\n") });
      i += 1;
      continue;
    }

    const heading = /^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$/.exec(line);
    if (heading) {
      flush();
      blocks.push({ type: "heading", level: heading[1].length, text: heading[2] });
      i += 1;
      continue;
    }

    if (/^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/.test(line)) {
      flush();
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    if (/^\s{0,3}>\s?/.test(line)) {
      flush();
      const quoteLines: string[] = [];
      while (i < lines.length && /^\s{0,3}>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^\s{0,3}>\s?/, ""));
        i += 1;
      }
      blocks.push({ type: "quote", text: quoteLines.join("\n") });
      continue;
    }

    if (i + 1 < lines.length && line.includes("|") && isTableSeparator(lines[i + 1])) {
      const header = splitTableRow(line);
      const aligns = splitTableRow(lines[i + 1]).map(cellAlign);
      if (header.length > 0 && aligns.length === header.length) {
        flush();
        i += 2;
        const rows: string[][] = [];
        while (i < lines.length && lines[i].includes("|") && lines[i].trim() !== "") {
          rows.push(splitTableRow(lines[i]));
          i += 1;
        }
        blocks.push({ type: "table", header, aligns, rows });
        continue;
      }
    }

    const bullet = /^\s*[-*]\s+(.+)$/.exec(line);
    const numbered = /^\s*(\d{1,9})[.)]\s+(.+)$/.exec(line);
    if (bullet) {
      pushListItem(false, bullet[1]);
    } else if (numbered) {
      pushListItem(true, numbered[2], Number(numbered[1]));
    } else if (line.trim() === "") {
      flush();
    } else {
      flushList();
      paragraph.push(line);
    }
    i += 1;
  }

  flush();
  return blocks;
}

/** A table separator row such as `| --- | :---: | ---: |` (at least one pipe). */
function isTableSeparator(line: string): boolean {
  if (!line.includes("|")) return false;
  const cells = splitTableRow(line);
  return cells.length > 0 && cells.every((c) => /^:?-+:?$/.test(c));
}

/** Splits `| a | b \| c |` into trimmed cells; `\|` stays a literal pipe. */
function splitTableRow(line: string): string[] {
  let body = line.trim();
  if (body.startsWith("|")) body = body.slice(1);
  if (body.endsWith("|") && !body.endsWith("\\|")) body = body.slice(0, -1);
  const cells: string[] = [];
  let cell = "";
  for (let k = 0; k < body.length; k += 1) {
    const ch = body[k];
    if (ch === "\\" && body[k + 1] === "|") {
      cell += "|";
      k += 1;
    } else if (ch === "|") {
      cells.push(cell.trim());
      cell = "";
    } else {
      cell += ch;
    }
  }
  cells.push(cell.trim());
  return cells;
}

function cellAlign(separator: string): CellAlign {
  const left = separator.startsWith(":");
  const right = separator.endsWith(":");
  if (left && right) return "center";
  if (right) return "right";
  if (left) return "left";
  return null;
}

function Block({ block, ctx }: { block: MdBlock; ctx: MarkdownRenderContext }): ReactNode {
  switch (block.type) {
    case "paragraph":
      return <p className="bs-md-p">{inline(block.text, ctx)}</p>;
    case "heading":
      return createElement(
        `h${block.level}`,
        { className: "bs-md-h" },
        inline(block.text, ctx),
      );
    case "quote":
      return (
        <blockquote className="bs-md-quote">
          {parseBlocks(block.text).map((inner, idx) => (
            <Block key={idx} block={inner} ctx={ctx} />
          ))}
        </blockquote>
      );
    case "hr":
      return <hr className="bs-md-hr" />;
    case "code":
      return (
        <pre className="bs-md-pre" data-lang={block.lang || undefined}>
          <code className={block.lang ? `bs-md-code language-${block.lang}` : "bs-md-code"}>
            {block.text}
          </code>
        </pre>
      );
    case "list": {
      const items = block.items.map((item, index) => (
        <li key={index}>{inline(item, ctx)}</li>
      ));
      return block.ordered ? (
        <ol className="bs-md-ol" start={block.start !== 1 ? block.start : undefined}>
          {items}
        </ol>
      ) : (
        <ul className="bs-md-ul">{items}</ul>
      );
    }
    case "table":
      return <Table {...block} ctx={ctx} />;
  }
}

function Table(props: {
  header: string[];
  aligns: CellAlign[];
  rows: string[][];
  ctx: MarkdownRenderContext;
}): ReactNode {
  const style = (column: number): CSSProperties | undefined => {
    const align = props.aligns[column];
    return align ? { textAlign: align } : undefined;
  };
  return (
    <table className="bs-md-table">
      <thead>
        <tr>
          {props.header.map((cell, column) => (
            <th key={column} style={style(column)}>
              {inline(cell, props.ctx)}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {props.rows.map((cells, row) => (
          <tr key={row}>
            {props.header.map((_, column) => (
              <td key={column} style={style(column)}>
                {inline(cells[column] ?? "", props.ctx)}
              </td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function isSafeHttpUrl(url: string): boolean {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

function isSafeExternalUrl(url: string): boolean {
  try {
    const parsed = new URL(url);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") return true;
    return parsed.protocol === "mailto:" && parsed.pathname.trim().length > 0;
  } catch {
    return false;
  }
}

function isSafeImageDataUrl(url: string): boolean {
  return /^data:image\/(?:png|jpeg|jpg|gif|webp);base64,[A-Za-z0-9+/=\s]+$/i.test(url.trim());
}

/** True for a relative file/doc reference (no URI scheme and not a pure `#anchor`). */
function isRelativeDocLink(href: string): boolean {
  const trimmed = href.trim();
  if (!trimmed || trimmed.startsWith("#")) return false;
  return !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed);
}

type ImageSource =
  | { kind: "remote"; url: string }
  | { kind: "data"; url: string }
  | { kind: "local"; path: string };

const RASTER_IMAGE_EXT = /\.(?:png|jpe?g|gif|webp)$/i;

function classifyImageSrc(raw: string): ImageSource | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (isSafeHttpUrl(trimmed)) return { kind: "remote", url: trimmed };
  if (isSafeImageDataUrl(trimmed)) return { kind: "data", url: trimmed };
  if (/^file:\/\//i.test(trimmed)) return { kind: "local", path: trimmed };
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) return null;
  if (
    trimmed.startsWith("/") ||
    trimmed.startsWith("~/") ||
    trimmed.startsWith("./") ||
    trimmed.startsWith("../") ||
    RASTER_IMAGE_EXT.test(trimmed)
  ) {
    return { kind: "local", path: trimmed };
  }
  return null;
}

/** Parses `url`, `<url>`, `url "title"`, or `<url> 'title'` from a Markdown link/image destination. */
function parseDestination(raw: string): { url: string; title?: string } | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  let body = trimmed;
  let title: string | undefined;
  const titled = /^(.+?)\s+(?:"([^"]*)"|'([^']*)')$/.exec(trimmed);
  if (titled) {
    body = titled[1].trim();
    title = titled[2] ?? titled[3];
  }
  if (body.startsWith("<") && body.endsWith(">")) {
    body = body.slice(1, -1).trim();
  }
  if (!body) return null;
  return { url: body, title };
}

function countChar(text: string, ch: string): number {
  let n = 0;
  for (let i = 0; i < text.length; i += 1) {
    if (text[i] === ch) n += 1;
  }
  return n;
}

/** Strips trailing sentence punctuation and unbalanced closing brackets from a bare URL. */
function trimTrailingUrlPunctuation(raw: string): string {
  let end = raw.length;
  while (end > 0) {
    const ch = raw[end - 1];
    if (".,;:!?'\"`".includes(ch)) {
      end -= 1;
      continue;
    }
    const slice = raw.slice(0, end);
    if (ch === ")" && countChar(slice, ")") > countChar(slice, "(")) {
      end -= 1;
      continue;
    }
    if (ch === "]" && countChar(slice, "]") > countChar(slice, "[")) {
      end -= 1;
      continue;
    }
    if (ch === "}" && countChar(slice, "}") > countChar(slice, "{")) {
      end -= 1;
      continue;
    }
    break;
  }
  return raw.slice(0, end);
}

/** External `<a>` that asks Core to open in the OS default browser when inside `<SkinProvider>`. */
function ExternalLink({
  href,
  title,
  onOpenExternalLink,
  children,
}: {
  href: string;
  title?: string;
  onOpenExternalLink?: (url: string) => void;
  children: ReactNode;
}): ReactNode {
  const client = useOptionalSkinClient();

  function onClick(ev: MouseEvent<HTMLAnchorElement>): void {
    if (onOpenExternalLink) {
      ev.preventDefault();
      onOpenExternalLink(href);
      return;
    }
    if (client) {
      ev.preventDefault();
      void client.open_external_url({ url: href });
    }
  }

  return (
    <a
      className="bs-md-link"
      href={href}
      title={title}
      target="_blank"
      rel="noopener noreferrer"
      onClick={onClick}
    >
      {children}
    </a>
  );
}

function imageNameFromPath(src: string): string {
  const clean = src.split(/[?#]/)[0] ?? src;
  const parts = clean.split("/");
  return parts[parts.length - 1] || src;
}

/** Renders a Markdown `![alt](src)` image with remote/data/local loading and click-to-zoom. */
function MarkdownImage({
  alt,
  rawSrc,
  title,
  source,
  linked,
  ctx,
}: {
  alt: string;
  rawSrc: string;
  title?: string;
  source: ImageSource;
  /** When inside `[![alt](img)](href)`, clicking follows the outer link rather than zooming. */
  linked?: boolean;
  ctx: MarkdownRenderContext;
}): ReactNode {
  const client = useOptionalSkinClient();
  const [resolvedSrc, setResolvedSrc] = useState<string | undefined>(
    source.kind === "local" ? undefined : source.url,
  );
  const [failed, setFailed] = useState(false);
  const [zoomed, setZoomed] = useState(false);

  const localPath = source.kind === "local" ? source.path : null;
  const directUrl = source.kind === "local" ? undefined : source.url;

  useEffect(() => {
    setFailed(false);
    if (directUrl !== undefined) {
      setResolvedSrc(directUrl);
      return;
    }
    if (localPath === null) return;
    setResolvedSrc(undefined);
    let live = true;
    const loader = ctx.resolveImage
      ? ctx.resolveImage(localPath)
      : client
        ? loadLocalImage(client, localPath, ctx.projectId, ctx.sessionId)
        : null;
    if (!loader) {
      setFailed(true);
      return;
    }
    loader.then(
      (url) => {
        if (live) setResolvedSrc(url);
      },
      () => {
        if (live) setFailed(true);
      },
    );
    return () => {
      live = false;
    };
  }, [directUrl, localPath, client, ctx.resolveImage, ctx.projectId, ctx.sessionId]);

  useEffect(() => {
    if (!zoomed) return;
    const onKey = (ev: KeyboardEvent): void => {
      if (ev.key === "Escape") setZoomed(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [zoomed]);

  const caption = title || alt || imageNameFromPath(rawSrc);

  if (failed) {
    if (source.kind === "remote") {
      return (
        <span className="bs-md-img-fallback" data-testid="md-image-fallback">
          <ExternalLink href={source.url} title={title} onOpenExternalLink={ctx.onOpenExternalLink}>
            {alt || source.url}
          </ExternalLink>
        </span>
      );
    }
    return (
      <span
        className="bs-md-img-fallback"
        data-testid="md-image-fallback"
        title={`${caption} (cannot be shown)`}
      >
        {alt || imageNameFromPath(rawSrc)}
      </span>
    );
  }

  if (!resolvedSrc) {
    return (
      <span className="bs-md-img-placeholder" data-testid="md-image-loading">
        {alt || imageNameFromPath(rawSrc)}
      </span>
    );
  }

  const img = (
    <img
      className="bs-md-img"
      src={resolvedSrc}
      alt={alt}
      title={title}
      loading={source.kind === "remote" ? "lazy" : undefined}
      referrerPolicy={source.kind === "remote" ? "no-referrer" : undefined}
      onError={() => setFailed(true)}
    />
  );

  if (linked) return img;

  return (
    <>
      <button
        type="button"
        className="bs-md-img-btn"
        data-testid="md-image"
        aria-label={alt ? `Open image: ${alt}` : "Open image"}
        title={caption}
        onClick={() => setZoomed(true)}
      >
        {img}
      </button>
      {zoomed &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            className="bs-image-overlay"
            role="dialog"
            aria-modal="true"
            aria-label={caption}
            data-testid="image-overlay"
            onClick={() => setZoomed(false)}
          >
            <img
              src={resolvedSrc}
              alt={alt}
              referrerPolicy={source.kind === "remote" ? "no-referrer" : undefined}
            />
            {caption && <span className="bs-image-overlay-caption">{caption}</span>}
          </div>,
          document.body,
        )}
    </>
  );
}

/** Plain text with `@mentions` replaced (no bare URLs; called on already-split plain slices). */
function plainMentions(text: string, keyBase: string, mention?: RenderMention): ReactNode[] {
  if (!mention) return [text];
  const out: ReactNode[] = [];
  let last = 0;
  for (const match of text.matchAll(MENTION)) {
    const at = match.index + match[1].length;
    out.push(text.slice(last, at), mention(match[2], `${keyBase}@${at}`));
    last = at + 1 + match[2].length;
  }
  out.push(text.slice(last));
  return out;
}

/** Plain text with bare `http(s)://` URLs and `@mentions` rendered. */
function plain(text: string, keyBase: string, ctx: MarkdownRenderContext): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  for (const match of text.matchAll(BARE_URL)) {
    const start = match.index;
    const cleaned = trimTrailingUrlPunctuation(match[0]);
    if (!isSafeHttpUrl(cleaned)) continue;
    if (start > last) {
      out.push(...plainMentions(text.slice(last, start), `${keyBase}:${last}`, ctx.mention));
    }
    out.push(
      <ExternalLink
        key={`${keyBase}:url:${start}`}
        href={cleaned}
        onOpenExternalLink={ctx.onOpenExternalLink}
      >
        {cleaned}
      </ExternalLink>,
    );
    last = start + cleaned.length;
  }
  if (last < text.length) {
    out.push(...plainMentions(text.slice(last), `${keyBase}:${last}`, ctx.mention));
  }
  return out;
}

const DEST_PATTERN = "(?:<[^>]+>|(?:[^()\\n]|\\([^()\\n]*\\))+)";
const INLINE_TOKEN = new RegExp(
  `(` +
    "`[^`]+`" +
    `|\\[!\\[[^\\]]*\\]\\(${DEST_PATTERN}\\)\\]\\(${DEST_PATTERN}\\)` +
    `|!\\[[^\\]]*\\]\\(${DEST_PATTERN}\\)` +
    `|\\*\\*[^*]+\\*\\*` +
    `|\\*[^*]+\\*` +
    `|\\[[^\\]]+\\]\\(${DEST_PATTERN}\\)` +
    `|<https?:\\/\\/[^\\s<>]+>` +
    `|<mailto:[^\\s<>]+>` +
    `)`,
  "g",
);

const LINKED_IMAGE_RE = new RegExp(
  `^\\[!\\[([^\\]]*)\\]\\((${DEST_PATTERN})\\)\\]\\((${DEST_PATTERN})\\)$`,
);
const IMAGE_RE = new RegExp(`^!\\[([^\\]]*)\\]\\((${DEST_PATTERN})\\)$`);
const LINK_RE = new RegExp(`^\\[([^\\]]+)\\]\\((${DEST_PATTERN})\\)$`);

/**
 * Inline `code`, **bold**, *italic*, images (`![alt](src)` and `[![alt](img)](link)`),
 * `[links](url)`, `<url>`, bare `http(s)://` URLs, relative doc links (with `onOpenLink`),
 * and `@mentions` (with `mention`); everything else is plain text.
 */
function inline(text: string, ctx: MarkdownRenderContext): ReactNode[] {
  return text.split(INLINE_TOKEN).flatMap((token, index): ReactNode | ReactNode[] => {
    // `split` with one capture group puts the tokens at the odd indexes.
    if (index % 2 === 0) return plain(token, String(index), ctx);
    if (token.startsWith("`")) {
      return (
        <code key={index} className="bs-md-inline-code">
          {token.slice(1, -1)}
        </code>
      );
    }
    if (token.startsWith("**")) {
      return <strong key={index}>{plain(token.slice(2, -2), `${index}`, ctx)}</strong>;
    }
    if (token.startsWith("*")) {
      return <em key={index}>{plain(token.slice(1, -1), `${index}`, ctx)}</em>;
    }
    if (token.startsWith("<") && token.endsWith(">")) {
      const inner = token.slice(1, -1);
      if (isSafeExternalUrl(inner)) {
        return (
          <ExternalLink key={index} href={inner} onOpenExternalLink={ctx.onOpenExternalLink}>
            {inner}
          </ExternalLink>
        );
      }
      return token;
    }
    const linkedImage = LINKED_IMAGE_RE.exec(token);
    if (linkedImage) {
      const imgDest = parseDestination(linkedImage[2]);
      const linkDest = parseDestination(linkedImage[3]);
      const imgSource = imgDest ? classifyImageSrc(imgDest.url) : null;
      if (imgDest && linkDest && imgSource) {
        const imageNode = (
          <MarkdownImage
            alt={linkedImage[1]}
            rawSrc={imgDest.url}
            title={imgDest.title}
            source={imgSource}
            linked
            ctx={ctx}
          />
        );
        if (isSafeExternalUrl(linkDest.url)) {
          return (
            <ExternalLink
              key={index}
              href={linkDest.url}
              title={linkDest.title}
              onOpenExternalLink={ctx.onOpenExternalLink}
            >
              {imageNode}
            </ExternalLink>
          );
        }
        if (ctx.onOpenLink && isRelativeDocLink(linkDest.url)) {
          return (
            <button
              key={index}
              type="button"
              className="bs-md-link"
              data-md-link={linkDest.url}
              onClick={() => ctx.onOpenLink?.(linkDest.url)}
            >
              {imageNode}
            </button>
          );
        }
      }
      return token;
    }
    const image = IMAGE_RE.exec(token);
    if (image) {
      const dest = parseDestination(image[2]);
      const source = dest ? classifyImageSrc(dest.url) : null;
      if (dest && source) {
        return (
          <MarkdownImage
            key={index}
            alt={image[1]}
            rawSrc={dest.url}
            title={dest.title}
            source={source}
            ctx={ctx}
          />
        );
      }
      return token;
    }
    const link = LINK_RE.exec(token);
    if (link) {
      const dest = parseDestination(link[2]);
      if (dest && isSafeExternalUrl(dest.url)) {
        return (
          <ExternalLink
            key={index}
            href={dest.url}
            title={dest.title}
            onOpenExternalLink={ctx.onOpenExternalLink}
          >
            {link[1]}
          </ExternalLink>
        );
      }
      if (dest && ctx.onOpenLink && isRelativeDocLink(dest.url)) {
        return (
          <button
            key={index}
            type="button"
            className="bs-md-link"
            data-md-link={dest.url}
            onClick={() => ctx.onOpenLink?.(dest.url)}
          >
            {link[1]}
          </button>
        );
      }
    }
    return token;
  });
}
