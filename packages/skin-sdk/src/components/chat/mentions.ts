import type { WorldBot } from "../../types.js";

/** An `@` and the letters after it at the end of the text, at the start of a word. */
const MENTION_AT_END = /(^|\s)@([a-zA-Z0-9_-]*)$/;

/** The name a Bot is mentioned by: `reviewer` for `bot_reviewer`. */
export function botSlug(bot: WorldBot): string {
  return bot.id.replace(/^bot_/, "");
}

/** What the user typed after the `@` that ends `text`. `null`: the text ends with no mention. */
export function mentionPrefix(text: string): string | null {
  return MENTION_AT_END.exec(text)?.[2] ?? null;
}

/** The Bots whose slug or name starts with `prefix`. */
export function mentionSuggestions(bots: WorldBot[], prefix: string | null): WorldBot[] {
  if (prefix === null) return [];
  const needle = prefix.toLowerCase();
  return bots.filter(
    (bot) =>
      botSlug(bot).toLowerCase().startsWith(needle) || bot.name.toLowerCase().startsWith(needle),
  );
}

/** `draft` with `@slug ` in place of the mention the user started, or added at the end. */
export function insertMention(draft: string, bot: WorldBot): string {
  const mention = `@${botSlug(bot)} `;
  if (MENTION_AT_END.test(draft)) {
    return draft.replace(MENTION_AT_END, (_match, before: string) => `${before}${mention}`);
  }
  const separator = draft.length > 0 && !draft.endsWith(" ") ? " " : "";
  return `${draft}${separator}${mention}`;
}
