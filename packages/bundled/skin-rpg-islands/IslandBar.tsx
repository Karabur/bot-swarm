import type { ReactNode } from "react";
import { useWorld, type ProjectId } from "@bot-swarm/skin-sdk";
import { QuickActions } from "./QuickActions.js";

export interface IslandBarProps {
  /** The Project whose island is on the stage. */
  projectId?: ProjectId;
  onSelectProject: (projectId: ProjectId) => void;
}

/** The top bar: one tab for each Project, and the quick actions of the selected Project. */
export function IslandBar({ projectId, onSelectProject }: IslandBarProps): ReactNode {
  const world = useWorld();
  return (
    <header className="rpg-island-bar">
      {/* Islands are this skin's picture of Projects; say so (review-3 U24). */}
      <div className="rpg-islands-tabs" role="group" aria-label="Projects">
        {world.getProjects().map((project) => {
          const active = project.id === projectId;
          return (
            <button
              key={project.id}
              type="button"
              className="rpg-btn"
              data-island-project-id={project.id}
              data-active={active}
              title={`Project: ${project.name}`}
              aria-pressed={active}
              onClick={() => onSelectProject(project.id)}
            >
              {`🏝 ${project.name}`}
            </button>
          );
        })}
      </div>
      <QuickActions projectId={projectId} />
    </header>
  );
}
