import { el } from "./dom.js";

/**
 * Renders markdown into DOM nodes safely without `innerHTML`.
 * Supports fenced code blocks (```lang), inline `code`, **bold**, *italic*,
 * bullet lists (`- ` / `* `), and safe `http(s)://` links.
 * All raw HTML tags (`<script>`, `<img onerror=...>`, etc.) are rendered strictly as text.
 */
export function renderSafeMarkdown(raw: string): DocumentFragment {
  const frag = document.createDocumentFragment();
  const normalized = raw.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");

  let i = 0;
  let paragraphLines: string[] = [];
  let listItems: string[] = [];

  const flushParagraph = (): void => {
    if (paragraphLines.length === 0) return;
    const p = el("p", { className: "bs-md-p" });
    appendInlineNodes(p, paragraphLines.join("\n"));
    frag.appendChild(p);
    paragraphLines = [];
  };

  const flushList = (): void => {
    if (listItems.length === 0) return;
    const ul = el("ul", { className: "bs-md-ul" });
    for (const item of listItems) {
      const li = el("li");
      appendInlineNodes(li, item);
      ul.appendChild(li);
    }
    frag.appendChild(ul);
    listItems = [];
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

    const listMatch = /^\s*[-*]\s+(.+)$/.exec(line);
    if (listMatch) {
      flushParagraph();
      listItems.push(listMatch[1]);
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
