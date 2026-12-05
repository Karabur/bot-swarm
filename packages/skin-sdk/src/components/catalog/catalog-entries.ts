import type { CatalogListEntry, CatalogWithItems } from "../../types.js";

/** Normalizes host payloads (`descriptor` vs `catalog`, missing arrays). */
export function normalizeCatalogEntries(raw: unknown): CatalogListEntry[] {
  if (!Array.isArray(raw)) return [];
  const out: CatalogListEntry[] = [];
  for (const entry of raw as Array<Partial<CatalogListEntry> & Partial<CatalogWithItems>>) {
    const catalog = entry?.catalog ?? entry?.descriptor;
    if (!catalog) continue;
    out.push({
      catalog: { ...catalog, launch_schema: catalog.launch_schema ?? [] },
      items: (entry.items ?? []).map((i) => ({ ...i, inputs: i.inputs ?? [] })),
      load_errors: entry.load_errors ?? [],
    });
  }
  return out;
}

/** Heading for a catalog's load errors, e.g. "2 workflow files could not be loaded". */
export function describeLoadErrors(entry: CatalogListEntry): string {
  const n = entry.load_errors?.length ?? 0;
  if (entry.catalog.catalog_id === "workflows") {
    return `${n} workflow ${n === 1 ? "file" : "files"} could not be loaded`;
  }
  return `${n} ${n === 1 ? "source" : "sources"} in ${entry.catalog.title} could not be loaded`;
}
