/**
 * Minimal TOML writing for the Bot editor (review-3 U12): replaces the `[[triggers]]` tables of
 * a `bot.toml` text with a serialized trigger list, and leaves every other line as it was.
 */

const BARE_KEY = /^[A-Za-z0-9_-]+$/;

function tomlKey(key: string): string {
  return BARE_KEY.test(key) ? key : JSON.stringify(key);
}

/**
 * A JSON value as an inline TOML value. `null`/`undefined` have no TOML form: the caller drops
 * such keys (serde reads a missing `Option` as `None`).
 */
export function tomlInlineValue(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") {
    // A JSON string literal is a valid TOML basic string (same escapes).
    return JSON.stringify(value);
  }
  if (typeof value === "number") {
    if (!Number.isFinite(value)) return null;
    return String(value);
  }
  if (typeof value === "boolean") return value ? "true" : "false";
  if (Array.isArray(value)) {
    const items = value.map(tomlInlineValue).filter((v): v is string => v !== null);
    return `[${items.join(", ")}]`;
  }
  if (typeof value === "object") {
    const parts: string[] = [];
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
      const rendered = tomlInlineValue(v);
      if (rendered !== null) parts.push(`${tomlKey(k)} = ${rendered}`);
    }
    return parts.length ? `{ ${parts.join(", ")} }` : "{}";
  }
  return null;
}

/** One `[[name]]` table per entry; `kind` first, nested objects as inline tables. */
export function serializeArrayOfTables(name: string, entries: ReadonlyArray<object>): string {
  const blocks: string[] = [];
  for (const entry of entries) {
    const lines = [`[[${name}]]`];
    const record = entry as Record<string, unknown>;
    const keys = Object.keys(record).sort((a, b) =>
      a === "kind" ? -1 : b === "kind" ? 1 : 0,
    );
    for (const key of keys) {
      const rendered = tomlInlineValue(record[key]);
      if (rendered !== null) lines.push(`${tomlKey(key)} = ${rendered}`);
    }
    blocks.push(lines.join("\n"));
  }
  return blocks.join("\n\n");
}

/**
 * Removes every `[[name]]` table (with its `[name.x]` / `[[name.x]]` sub-tables) from `toml`.
 * Lines inside multi-line strings are never read as headers.
 */
export function removeArrayOfTables(toml: string, name: string): string {
  const out: string[] = [];
  let inTable = false;
  let openQuote: string | null = null;
  const own = new RegExp(`^\\[\\[\\s*${name}\\s*\\]\\]`);
  const sub = new RegExp(`^\\[\\[?\\s*${name}\\s*\\.`);
  for (const line of toml.split("\n")) {
    if (openQuote) {
      if (countOf(line, openQuote) % 2 === 1) openQuote = null;
      if (!inTable) out.push(line);
      continue;
    }
    const trimmed = line.trim();
    if (own.test(trimmed)) {
      inTable = true;
    } else if (trimmed.startsWith("[")) {
      if (!(inTable && sub.test(trimmed))) inTable = false;
    }
    if (!inTable) out.push(line);
    for (const q of ['"""', "'''"]) {
      if (countOf(line, q) % 2 === 1) {
        openQuote = q;
        break;
      }
    }
  }
  return out.join("\n");
}

function countOf(line: string, needle: string): number {
  let n = 0;
  let i = line.indexOf(needle);
  while (i !== -1) {
    n += 1;
    i = line.indexOf(needle, i + needle.length);
  }
  return n;
}

/** `toml` with its `[[triggers]]` replaced by `triggers` (appended at the end). */
export function replaceTriggersInToml(toml: string, triggers: ReadonlyArray<object>): string {
  const rest = removeArrayOfTables(toml, "triggers").replace(/\s+$/, "");
  const tables = serializeArrayOfTables("triggers", triggers);
  if (!tables) return rest ? `${rest}\n` : "";
  return rest ? `${rest}\n\n${tables}\n` : `${tables}\n`;
}
