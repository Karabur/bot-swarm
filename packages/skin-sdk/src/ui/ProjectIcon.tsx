import type { ReactNode } from "react";
import { useWorld } from "../sdk-context.js";
import type { ProjectId, WorldProject } from "../types.js";
import { useLucideIcon } from "../utils/lucide-catalog.js";
import type { WorldStore } from "../world-store.js";
import { Icon, IconNodeSvg } from "./Icon.js";

/** The name of the place for topics that belong to no Project. */
export const GENERAL_LABEL = "General";

/** The name of a Project, or "General" for `null`. */
export function projectName(world: WorldStore, projectId: ProjectId | null): string {
  if (projectId === null) return GENERAL_LABEL;
  return world.getProjects().find((p) => p.id === projectId)?.name ?? projectId;
}

/**
 * Two letters for a Project without an icon: the first letters of its first two words
 * ("Acme Billing": AB), or the first two letters of one word ("Website": WE).
 */
export function projectLetters(name: string): string {
  const words = name.match(/[\p{L}\p{N}]+/gu) ?? [];
  const [first = "P", second] = words;
  const letters = second ? [...first].slice(0, 1).concat([...second][0] ?? "") : [...first].slice(0, 2);
  return letters.join("").toUpperCase();
}

/**
 * The mark of a Project, the same everywhere it shows: its Lucide icon (`project.icon`), or
 * two letters when it has none, while the icon loads, and when the name is not a Lucide icon.
 * Nothing for no Project.
 */
export function ProjectIcon({
  project,
  className = "bs-proj-glyph",
}: {
  project: Pick<WorldProject, "name" | "icon"> | undefined;
  className?: string;
}): ReactNode {
  const node = useLucideIcon(project?.icon);
  if (!project) return <span className={className} data-project-icon="" aria-hidden="true" />;
  if (node) {
    return (
      <span className={className} data-project-icon={project.icon} aria-hidden="true">
        <IconNodeSvg node={node} className="bs-proj-glyph-svg" />
      </span>
    );
  }
  return (
    <span className={className} data-project-icon="" data-letters="true" aria-hidden="true">
      {projectLetters(project.name)}
    </span>
  );
}

/** The mark of a Project by its id; a circle for "General" (`null`). */
export function ProjectMark({
  projectId,
  className = "bs-proj-glyph",
}: {
  projectId: ProjectId | null;
  className?: string;
}): ReactNode {
  const world = useWorld();
  if (projectId === null) {
    return (
      <span className={className} data-project-icon="general" aria-hidden="true">
        <Icon name="circle" className="bs-proj-glyph-general" />
      </span>
    );
  }
  const project = world.getProjects().find((p) => p.id === projectId);
  return <ProjectIcon project={project ?? { name: projectId }} className={className} />;
}
