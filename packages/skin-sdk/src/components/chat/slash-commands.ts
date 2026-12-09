import type { ChatCommandSpec } from "../../ipc.js";

/**
 * Slash commands in the composer: when the popup is open, how commands match what was typed,
 * and which message runs a command. The host lists the commands (`chat_commands_list`).
 */

/** How well a command matches the typed text, best (lowest) first. */
export const MatchTier = {
  ExactName: 0,
  NamePrefix: 1,
  /** The text starts a word of the name, after `-`, `_` or `:` (`/api` → `/setup-api-key`). */
  NameWordPrefix: 2,
  NameSubstring: 3,
  /** The letters of the text appear in order in the name (`/sak` → `/setup-api-key`). */
  NameFuzzy: 4,
  DescriptionSubstring: 5,
  DescriptionFuzzy: 6,
} as const;
export type MatchTier = (typeof MatchTier)[keyof typeof MatchTier];

/** A command that matches, with the characters of its name to highlight. */
export interface CommandMatch {
  command: ChatCommandSpec;
  tier: MatchTier;
  /** Indexes into `command.name` of the matched characters (empty for description matches). */
  highlight: number[];
}

const WHITESPACE = /\s/;

/**
 * The text after `/` that the popup filters by, or `null` when the popup is closed: the draft
 * must start with `/`, and the caret must still be in its first word (no whitespace before it).
 */
export function slashQuery(draft: string, caret: number): string | null {
  if (!draft.startsWith("/")) return null;
  const end = firstTokenEnd(draft);
  if (caret < 1 || caret > end) return null;
  return draft.slice(1, end);
}

function firstTokenEnd(text: string): number {
  for (let i = 0; i < text.length; i++) {
    if (WHITESPACE.test(text[i]!)) return i;
  }
  return text.length;
}

function range(start: number, length: number): number[] {
  return Array.from({ length }, (_, i) => start + i);
}

/** Indexes of `needle`'s characters found in order in `hay`, or `null`. */
function subsequence(hay: string, needle: string): number[] | null {
  const found: number[] = [];
  let from = 0;
  for (const ch of needle) {
    const at = hay.indexOf(ch, from);
    if (at < 0) return null;
    found.push(at);
    from = at + 1;
  }
  return found;
}

function wordPrefix(name: string, query: string): number | null {
  for (let i = 1; i < name.length; i++) {
    if ("-_:".includes(name[i - 1]!) && name.startsWith(query, i)) return i;
  }
  return null;
}

/** How `command` matches `query` (lowercase compare), or `null`. */
export function matchCommand(command: ChatCommandSpec, query: string): CommandMatch | null {
  const name = command.name.toLowerCase();
  const q = query.toLowerCase();
  const make = (tier: MatchTier, highlight: number[] = []): CommandMatch => ({ command, tier, highlight });
  if (!q) return make(MatchTier.ExactName);
  if (name === q) return make(MatchTier.ExactName, range(0, q.length));
  if (name.startsWith(q)) return make(MatchTier.NamePrefix, range(0, q.length));
  const word = wordPrefix(name, q);
  if (word !== null) return make(MatchTier.NameWordPrefix, range(word, q.length));
  const at = name.indexOf(q);
  if (at >= 0) return make(MatchTier.NameSubstring, range(at, q.length));
  const fuzzy = subsequence(name, q);
  if (fuzzy) return make(MatchTier.NameFuzzy, fuzzy);
  const description = command.description.toLowerCase();
  if (description.includes(q)) return make(MatchTier.DescriptionSubstring);
  if (subsequence(description, q)) return make(MatchTier.DescriptionFuzzy);
  return null;
}

/**
 * The commands that match `query`, best first: exact name, name prefix, name word prefix,
 * name substring, name fuzzy, description substring, description fuzzy; by name within a tier.
 * An empty query lists every command by name.
 */
export function rankCommands(commands: ChatCommandSpec[], query: string): CommandMatch[] {
  return commands
    .map((command) => matchCommand(command, query))
    .filter((m): m is CommandMatch => m !== null)
    .sort((a, b) => a.tier - b.tier || a.command.name.localeCompare(b.command.name));
}

/** A message that runs a command: its first word is `/<name>` of a known command. */
export interface ParsedCommand {
  command: ChatCommandSpec;
  /** The text after the name, trimmed. */
  args: string;
}

/**
 * The command that `text` runs, or `null` when it is a normal message (it does not start with
 * `/`, or its first word names no known command: such text goes to the Bot as it is).
 */
export function parseSlashCommand(text: string, commands: ChatCommandSpec[]): ParsedCommand | null {
  const trimmed = text.trimStart();
  if (!trimmed.startsWith("/")) return null;
  const end = firstTokenEnd(trimmed);
  const name = trimmed.slice(1, end);
  const command = commands.find((c) => c.name === name);
  if (!command) return null;
  return { command, args: trimmed.slice(end).trim() };
}

/** The draft after Tab (or Enter on a command that needs arguments) completes `command`. */
export function completedDraft(command: ChatCommandSpec, draft: string): string {
  const rest = draft.slice(firstTokenEnd(draft)).trimStart();
  const head = `/${command.name}`;
  if (command.takes_args) return rest ? `${head} ${rest}` : `${head} `;
  return rest ? `${head} ${rest}` : head;
}
