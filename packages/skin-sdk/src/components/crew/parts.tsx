import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId } from "../../types.js";
import { BotFace, EveryoneFace } from "../../ui/BotFace.js";
import { ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { EVERYONE_LABEL } from "../../utils/channels.js";
import type { WorldStore } from "../../world-store.js";
import type { TopicSign } from "./topics.js";
import "./crew.css";

const SIGN_LABEL = { needs: "Needs you", working: "Working" } as const;

/** The small sign of a topic: an amber dot (needs you), a ring (working), or nothing. */
export function Sign({ sign }: { sign: TopicSign }): ReactNode {
  if (!sign) return null;
  const label = SIGN_LABEL[sign];
  return <span className="bs-sign" data-sign={sign} role="img" aria-label={label} title={label} />;
}

/** The same sign as words, or `idle` when the topic has none. */
export function SignText({ sign, idle }: { sign: TopicSign; idle?: string }): ReactNode {
  return (
    <span className="bs-sign-text" data-sign={sign ?? ""}>
      {sign ? SIGN_LABEL[sign] : idle}
    </span>
  );
}

/** The name of a Bot; "Everyone" for `null`. */
export function botName(world: WorldStore, botId: BotId | null): string {
  if (botId === null) return EVERYONE_LABEL;
  return world.getBots().find((b) => b.id === botId)?.name ?? botId;
}

/** The face of a Bot by its id; the mark of "Everyone" for `null`. */
export function Face({ botId, size }: { botId: BotId | null; size?: number }): ReactNode {
  const world = useWorld();
  if (botId === null) return <EveryoneFace size={size} />;
  return <BotFace bot={world.getBots().find((b) => b.id === botId) ?? { id: botId }} size={size} />;
}

/** Who and where, in one line: "Developer · AB Acme Billing". General is not named. */
export function Where({ botId, projectId }: { botId: BotId | null; projectId: ProjectId | null }): ReactNode {
  const world = useWorld();
  return (
    <span className="bs-where">
      <span>{botName(world, botId)}</span>
      {projectId !== null && (
        <>
          <span aria-hidden="true">·</span>
          <ProjectMark projectId={projectId} />
          <span className="bs-cut">{projectName(world, projectId)}</span>
        </>
      )}
    </span>
  );
}

/** One row of a page, the Overview or the search: a mark, a title, a second line, the state. */
export function CrewRow(props: {
  mark?: ReactNode;
  title: ReactNode;
  sub?: ReactNode;
  right?: ReactNode;
  active?: boolean;
  onOpen: () => void;
  /** `data-*` attributes and the role in a list. */
  attrs?: Record<string, string | boolean | undefined>;
}): ReactNode {
  return (
    <button
      type="button"
      className="bs-crew-row"
      data-active={props.active}
      onClick={props.onOpen}
      {...props.attrs}
    >
      {props.mark}
      <span className="bs-crew-text">
        <span className="bs-crew-title">{props.title}</span>
        {props.sub && <span className="bs-crew-sub">{props.sub}</span>}
      </span>
      {props.right}
    </button>
  );
}
