import { el } from "./dom.js";

/**
 * Renders markdown into DOM nodes safely without `innerHTML`.
 * Supports fenced code blocks (```lang), ATX headings (`#` to `######`), inline `code`,
 * **bold**, *italic*, bullet lists (`- ` / `* `), numbered lists (`1. ` / `1) `), pipe tables
 * (a header row, a `---` separator row, then body rows) and safe `http(s)://` links.
 * Every piece of text is set with `textContent`, and links accept only http(s) URLs, so raw
 * HTML tags (`<script>`, `<img onerror=...>`, etc.) are rendered strictly as text.
 */
export function renderSafeMarkdown(raw: string): DocumentFragment {
  const frag = document.createDocumentFragment();
  const normalized = raw.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");

  let i = 0;
  let paragraphLines: string[] = [];
  let listItems: string[] = [];
  let listKind: "ul" | "ol" = "ul";
  let listStart = 1;

  const flushParagraph = (): void => {
    if (paragraphLines.length === 0) return;
    const p = el("p", { className: "bs-md-p" });
    appendInlineNodes(p, paragraphLines.join("\n"));
    frag.appendChild(p);
    paragraphLines = [];
  };

  const flushList = (): void => {
    if (listItems.length === 0) return;
    const list =
      listKind === "ol"
        ? el("ol", {
            className: "bs-md-ol",
            attrs: listStart !== 1 ? { start: String(listStart) } : undefined,
          })
        : el("ul", { className: "bs-md-ul" });
    for (const item of listItems) {
      const li = el("li");
      appendInlineNodes(li, item);
      list.appendChild(li);
    }
    frag.appendChild(list);
    listItems = [];
  };

  const pushListItem = (kind: "ul" | "ol", text: string, start = 1): void => {
    if (listItems.length > 0 && listKind !== kind) flushList();
    if (listItems.length === 0) {
      listKind = kind;
      listStart = start;
    }
    listItems.push(text);
  };

  while (i < lines.length) {
    const line = lines[i];

    if (line.trimStart().startsWith("```")) {
      flushParagraph();
      flushList();
      const lang = line.trimStart().slice(3).trim();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trimStart().startsWith("```")) {
        codeLines.push(lines[i]);
        i += 1;
      }
      const pre = el("pre", { className: "bs-md-pre" });
      if (lang) {
        pre.dataset.lang = lang;
      }
      const code = el("code", {
        className: lang ? `bs-md-code language-${lang}` : "bs-md-code",
        text: codeLines.join("\n"),
      });
      pre.appendChild(code);
      frag.appendChild(pre);
      i += 1;
      continue;
    }

    const headingMatch = /^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$/.exec(line);
    if (headingMatch) {
      flushParagraph();
      flushList();
      const level = headingMatch[1].length;
      const tag = `h${level}` as "h1" | "h2" | "h3" | "h4" | "h5" | "h6";
      const heading = el(tag, { className: "bs-md-h" });
      appendInlineNodes(heading, headingMatch[2]);
      frag.appendChild(heading);
      i += 1;
      continue;
    }

    if (i + 1 < lines.length && line.includes("|") && isTableSeparator(lines[i + 1])) {
      const header = splitTableRow(line);
      const aligns = splitTableRow(lines[i + 1]).map(cellAlign);
      if (header.length > 0 && aligns.length === header.length) {
        flushParagraph();
        flushList();
        i += 2;
        const rows: string[][] = [];
        while (i < lines.length && lines[i].includes("|") && lines[i].trim() !== "") {
          rows.push(splitTableRow(lines[i]));
          i += 1;
        }
        frag.appendChild(buildTable(header, aligns, rows));
        continue;
      }
    }

    const listMatch = /^\s*[-*]\s+(.+)$/.exec(line);
    if (listMatch) {
      flushParagraph();
      pushListItem("ul", listMatch[1]);
      i += 1;
      continue;
    }

    const orderedMatch = /^\s*(\d{1,9})[.)]\s+(.+)$/.exec(line);
    if (orderedMatch) {
      flushParagraph();
      pushListItem("ol", orderedMatch[2], Number(orderedMatch[1]));
      i += 1;
      continue;
    }

    if (line.trim() === "") {
      flushParagraph();
      flushList();
      i += 1;
      continue;
    }

    flushList();
    paragraphLines.push(line);
    i += 1;
  }

  flushParagraph();
  flushList();
  return frag;
}

type CellAlign = "left" | "center" | "right" | null;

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

function cellAlign(sep: string): CellAlign {
  const left = sep.startsWith(":");
  const right = sep.endsWith(":");
  if (left && right) return "center";
  if (right) return "right";
  if (left) return "left";
  return null;
}

function buildTable(header: string[], aligns: CellAlign[], rows: string[][]): HTMLElement {
  const table = el("table", { className: "bs-md-table" });
  const fill = (row: HTMLTableRowElement, cells: string[], tag: "th" | "td"): void => {
    for (let c = 0; c < header.length; c += 1) {
      const cell = el(tag);
      const align = aligns[c];
      if (align) cell.style.textAlign = align;
      appendInlineNodes(cell, cells[c] ?? "");
      row.appendChild(cell);
    }
  };
  const headRow = el("tr");
  fill(headRow, header, "th");
  table.appendChild(el("thead", {}, [headRow]));
  const tbody = el("tbody");
  for (const cells of rows) {
    const row = el("tr");
    fill(row, cells, "td");
    tbody.appendChild(row);
  }
  table.appendChild(tbody);
  return table;
}

function isSafeHttpUrl(url: string): boolean {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

function appendInlineNodes(parent: HTMLElement, text: string): void {
  const tokenPattern =
    /(`[^`]+`|\*\*[^*]+\*\*|\*[^*]+\*|\[[^\]]+\]\([^)]+\))/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = tokenPattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      parent.appendChild(
        document.createTextNode(text.slice(lastIndex, match.index)),
      );
    }

    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      parent.appendChild(
        el("code", { className: "bs-md-inline-code", text: token.slice(1, -1) }),
      );
    } else if (token.startsWith("**") && token.endsWith("**")) {
      parent.appendChild(el("strong", { text: token.slice(2, -2) }));
    } else if (token.startsWith("*") && token.endsWith("*")) {
      parent.appendChild(el("em", { text: token.slice(1, -1) }));
    } else if (token.startsWith("[")) {
      const linkMatch = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(token);
      if (linkMatch && isSafeHttpUrl(linkMatch[2])) {
        parent.appendChild(
          el("a", {
            text: linkMatch[1],
            attrs: {
              href: linkMatch[2],
              target: "_blank",
              rel: "noopener noreferrer",
            },
          }),
        );
      } else {
        parent.appendChild(document.createTextNode(token));
      }
    }

    lastIndex = match.index + token.length;
  }

  if (lastIndex < text.length) {
    parent.appendChild(document.createTextNode(text.slice(lastIndex)));
  }
}
