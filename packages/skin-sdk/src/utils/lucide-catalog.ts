import { useSyncExternalStore } from "react";
import { ICONS, type IconNode } from "./icons.js";

/**
 * Every Lucide icon (https://lucide.dev, ISC license), for icons the user picks: the icon of a
 * Project. The full set is large (about 2,000 icons), so it is not in the SDK bundle. The first
 * call of `loadLucideCatalog` (or the first render of `useLucideIcon` with an icon outside
 * `ICONS`) loads it as a separate chunk.
 *
 * Names are kebab-case, as on lucide.dev: `rocket`, `building-2`, `circle-alert`.
 */

/** One icon of the catalog. */
export interface LucideIcon {
  /** The kebab-case name that `project.settings.toml` stores. */
  name: string;
  node: IconNode;
  /** The lowercase words of the name and its aliases, for search. */
  terms: string;
}

export interface LucideCatalog {
  /** Every icon once (aliases folded in), by name. */
  icons: LucideIcon[];
  /** The icon of a name or an alias. */
  find: (name: string) => IconNode | undefined;
}

/** `building-2` → `Building2`: the key of the icon in Lucide's export. */
export function lucideKey(name: string): string {
  return name
    .split("-")
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join("");
}

/** `Building2` → `building-2`, `ArrowDown01` → `arrow-down-01`. `lucideKey` reverses it. */
export function lucideName(key: string): string {
  return key
    .replace(/([a-z0-9])([A-Z])/g, "$1-$2")
    .replace(/([A-Za-z])([0-9])/g, "$1-$2")
    .toLowerCase();
}

function buildCatalog(all: Record<string, IconNode>): LucideCatalog {
  // Aliases are the same object under another key. The longest key is nearly always the
  // current name (`CircleAlert`, not `AlertCircle`); every key goes into the search terms.
  const byNode = new Map<IconNode, string[]>();
  for (const [key, node] of Object.entries(all)) {
    const keys = byNode.get(node);
    if (keys) keys.push(key);
    else byNode.set(node, [key]);
  }
  const icons: LucideIcon[] = [];
  for (const [node, keys] of byNode) {
    const main = keys.reduce((a, b) => (b.length > a.length ? b : a));
    const names = keys.map(lucideName);
    icons.push({
      name: lucideName(main),
      node,
      terms: [...new Set(names.flatMap((n) => [n, ...n.split("-")]))].join(" "),
    });
  }
  icons.sort((a, b) => a.name.localeCompare(b.name));
  return { icons, find: (name) => all[lucideKey(name)] };
}

let catalog: LucideCatalog | undefined;
let loading: Promise<LucideCatalog> | undefined;
const listeners = new Set<() => void>();

/** Loads the catalog once; later calls return the same promise. */
export function loadLucideCatalog(): Promise<LucideCatalog> {
  loading ??= import("lucide").then((mod) => {
    catalog = buildCatalog(mod.icons as unknown as Record<string, IconNode>);
    for (const listener of listeners) listener();
    return catalog;
  });
  return loading;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The catalog, or `undefined` until it has loaded. Loads it on the first call. */
export function useLucideCatalog(): LucideCatalog | undefined {
  const current = useSyncExternalStore(subscribe, () => catalog);
  if (!current) void loadLucideCatalog();
  return current;
}

/**
 * The icon of `name`, or `undefined` while the catalog loads and when there is no such icon.
 * Icons of `ICONS` need no load.
 */
export function useLucideIcon(name: string | null | undefined): IconNode | undefined {
  const bundled = name ? (ICONS as Record<string, IconNode>)[name] : undefined;
  const current = useSyncExternalStore(subscribe, () => catalog);
  if (!name || bundled) return bundled;
  if (!current) {
    void loadLucideCatalog();
    return undefined;
  }
  return current.find(name);
}

/**
 * The icons that match `query`, best first: the name itself, then names that start with it,
 * then a word that starts with it, then a name that contains it. All icons for an empty query.
 */
export function searchLucideIcons(icons: LucideIcon[], query: string): LucideIcon[] {
  const q = query.trim().toLowerCase().replace(/\s+/g, "-");
  if (!q) return icons;
  const words = q.split("-").filter(Boolean);
  const scored: Array<{ icon: LucideIcon; score: number }> = [];
  for (const icon of icons) {
    let score: number;
    if (icon.name === q) score = 0;
    else if (icon.name.startsWith(q)) score = 1;
    else if (words.every((w) => icon.terms.split(" ").some((t) => t.startsWith(w)))) score = 2;
    else if (icon.terms.includes(q)) score = 3;
    else continue;
    scored.push({ icon, score });
  }
  scored.sort((a, b) => a.score - b.score || a.icon.name.localeCompare(b.icon.name));
  return scored.map((s) => s.icon);
}
