import type { ReactNode } from "react";
import type { WorldProject } from "../types.js";
import { useLucideIcon } from "../utils/lucide-catalog.js";
import { Icon, IconNodeSvg } from "./Icon.js";

/**
 * The icon of a Project: its Lucide icon (`project.icon`), or its initial in a small square
 * when it has none, while the icon loads, and when the name is not a Lucide icon. Nothing for
 * no Project. It takes the size of the text around it; `.bs-proj-glyph` sets 16 px.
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
  const initial = (project.name.trim()[0] ?? "P").toUpperCase();
  return (
    <span className={className} data-project-icon="" data-initial="true" aria-hidden="true">
      {initial}
    </span>
  );
}

/** The icon of "No Project": a chat that runs in the default working folder. */
export function NoProjectIcon({ className = "bs-proj-glyph" }: { className?: string }): ReactNode {
  return (
    <span className={className} data-project-icon="none" aria-hidden="true">
      <Icon name="folder" className="bs-proj-glyph-svg" />
    </span>
  );
}
