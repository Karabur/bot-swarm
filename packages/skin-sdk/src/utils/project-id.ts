import type { ProjectId } from "../types.js";

/** A Project id from its name: `proj_<slug>`. */
export function projectIdFromName(name: string): ProjectId {
  const slug = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "");
  return `proj_${slug || Date.now()}`;
}
