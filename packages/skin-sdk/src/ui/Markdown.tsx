import { createElement, type CSSProperties, type ReactNode } from "react";

/**
 * Markdown as React elements. No raw HTML is ever inserted: every piece of text is a React
 * text node, and links accept only http(s) URLs, so tags such as `<script>` or
 * `<img onerror=...>` show as text.
 *
 * Supported: fenced code blocks (```lang), ATX headings (`#` to `######`), blockquotes (`> `),
 * horizontal rules (`---`), inline `code`, **bold**, *italic*, bullet lists (`- ` / `* `),
 * numbered lists (`1. ` / `1) `), pipe tables (a header row, a `---` separator row, then body
 * rows), `http(s)://` links, and relative document links via `onOpenLink`.
 *
 * With `renderMention`, each `@name` in plain text (not in code) becomes what it returns.
 */
export function Markdown({
  text,
  renderMention,
  onOpenLink,
}: {
  text: string;
  renderMention?: RenderMention;
  /** Called when the user clicks a relative (non-http) Markdown link, e.g. `./ux-rules.md`. */
  onOpenLink?: (href: string) => void;
}): ReactNode {
  return parseBlocks(text).map((block, index) => (
    <Block key={index} block={block} mention={renderMention} onOpenLink={onOpenLink} />
  ));
}

/** Renders the mention `@name` (without the `@`); `key` is its React key. */
export type RenderMention = (name: string, key: string) => ReactNode;

/**
 * `@name` after the start of the text, a space or an opening mark: the same rule as the
 * mention parser of Core, so an email address is no mention.
 */
const MENTION = /(^|[\s(\[{"',;:])@([A-Za-z0-9_-]+)/g;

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

function Block({
  block,
  mention,
  onOpenLink,
}: {
  block: MdBlock;
  mention?: RenderMention;
  onOpenLink?: (href: string) => void;
}): ReactNode {
  switch (block.type) {
    case "paragraph":
      return <p className="bs-md-p">{inline(block.text, mention, onOpenLink)}</p>;
    case "heading":
      return createElement(
        `h${block.level}`,
        { className: "bs-md-h" },
        inline(block.text, mention, onOpenLink),
      );
    case "quote":
      return (
        <blockquote className="bs-md-quote">
          {parseBlocks(block.text).map((inner, idx) => (
            <Block key={idx} block={inner} mention={mention} onOpenLink={onOpenLink} />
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
        <li key={index}>{inline(item, mention, onOpenLink)}</li>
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
      return <Table {...block} mention={mention} onOpenLink={onOpenLink} />;
  }
}

function Table(props: {
  header: string[];
  aligns: CellAlign[];
  rows: string[][];
  mention?: RenderMention;
  onOpenLink?: (href: string) => void;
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
              {inline(cell, props.mention, props.onOpenLink)}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {props.rows.map((cells, row) => (
          <tr key={row}>
            {props.header.map((_, column) => (
              <td key={column} style={style(column)}>
                {inline(cells[column] ?? "", props.mention, props.onOpenLink)}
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

/** True for a relative file/doc reference (no URI scheme and not a pure `#anchor`). */
function isRelativeDocLink(href: string): boolean {
  const trimmed = href.trim();
  if (!trimmed || trimmed.startsWith("#")) return false;
  return !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed);
}

const INLINE_TOKEN = /(`[^`]+`|\*\*[^*]+\*\*|\*[^*]+\*|\[[^\]]+\]\([^)]+\))/g;

/** Plain text, with each `@name` replaced by `mention` (when given). */
function plain(text: string, keyBase: string, mention?: RenderMention): ReactNode[] {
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

/**
 * Inline `code`, **bold**, *italic*, [links](https://…), relative doc links (with `onOpenLink`)
 * and `@mentions` (with `mention`); everything else is plain text.
 */
function inline(
  text: string,
  mention?: RenderMention,
  onOpenLink?: (href: string) => void,
): ReactNode[] {
  return text.split(INLINE_TOKEN).flatMap((token, index): ReactNode | ReactNode[] => {
    // `split` with one capture group puts the tokens at the odd indexes.
    if (index % 2 === 0) return plain(token, String(index), mention);
    if (token.startsWith("`")) {
      return (
        <code key={index} className="bs-md-inline-code">
          {token.slice(1, -1)}
        </code>
      );
    }
    if (token.startsWith("**")) {
      return <strong key={index}>{plain(token.slice(2, -2), `${index}`, mention)}</strong>;
    }
    if (token.startsWith("*")) {
      return <em key={index}>{plain(token.slice(1, -1), `${index}`, mention)}</em>;
    }
    const link = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(token);
    if (link) {
      if (isSafeHttpUrl(link[2])) {
        return (
          <a key={index} href={link[2]} target="_blank" rel="noopener noreferrer">
            {link[1]}
          </a>
        );
      }
      if (onOpenLink && isRelativeDocLink(link[2])) {
        return (
          <button
            key={index}
            type="button"
            className="bs-md-link"
            data-md-link={link[2]}
            onClick={() => onOpenLink(link[2])}
          >
            {link[1]}
          </button>
        );
      }
    }
    return token;
  });
}
