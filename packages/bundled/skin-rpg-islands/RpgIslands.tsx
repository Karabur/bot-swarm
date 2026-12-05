import { useState, type ReactNode } from "react";
import { useWorld, type ContextMountSpec, type ProjectId } from "@bot-swarm/skin-sdk";
import { IslandBar } from "./IslandBar.js";
import { WorldStage } from "./WorldStage.js";

export interface RpgIslandsProps {
  /** The context mounts of each Project, by Project id. The stage draws the external ones as portals. */
  mountsByProject?: Record<ProjectId, ContextMountSpec[]>;
}

/**
 * The RPG Islands skin: each Project is an island on a 2D canvas, with its Bots as heroes and
 * its background Sessions as monsters and watchtowers. The panels open in the SDK drawer.
 */
export function RpgIslands({ mountsByProject }: RpgIslandsProps): ReactNode {
  const world = useWorld();
  const [pickedProjectId, setPickedProjectId] = useState<ProjectId>();
  // The user's pick; else the first Project.
  const projectId = pickedProjectId ?? world.getProjects().at(0)?.id;

  return (
    <div className="rpg-shell">
      <IslandBar projectId={projectId} onSelectProject={setPickedProjectId} />
      <WorldStage
        projectId={projectId}
        mounts={projectId ? mountsByProject?.[projectId] : undefined}
      />
    </div>
  );
}
