import { useRef, useState, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { GENERAL_LABEL, ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { EVERYONE_LABEL } from "../../utils/channels.js";
import { ApprovalPanel, type DecisionRef } from "../approvals/ApprovalPanel.js";
import { formatRecentTime } from "../files/files-utils.js";
import { ProjectIconPicker } from "../projects/ProjectIconPicker.js";
import { CrewRow, Face, SignText, botName } from "./parts.js";
import { StartBox } from "./StartBox.js";
import { BotFaces } from "./TopicHeader.js";
import {
  groupTopics,
  placeOfTopic,
  type CrewPlace,
  type Door,
  type OpenPlace,
  type Topic,
  type TopicSign,
} from "./topics.js";
import "./crew.css";

export interface TopicPageProps {
  /** The page: a Bot, a Project, or a Bot in a Project. */
  place: Extract<CrewPlace, { kind: "page" }>;
  topics: Topic[];
  onOpen: OpenPlace;
  /** "About <Bot>": who they are and how they work. */
  onAboutBot?: (botId: BotId) => void;
  /** "About" of a Project: its context. */
  onAboutProject?: (projectId: ProjectId) => void;
  /** "Review" of a large decision (see `ApprovalPanelProps.onReview`). */
  onReviewDecision?: (decision: DecisionRef) => void;
}

const SIGN_ORDER: Record<string, number> = { needs: 0, working: 1 };
const signOrder = (sign: TopicSign): number => SIGN_ORDER[sign ?? ""] ?? 2;

/**
 * A list of topics, and a box that starts a new one. It has three ranges and looks the same in
 * each: all topics of a Bot by Project, all topics of a Project by person, or one Bot in one
 * Project (what needs the user first). Finished topics are at the end.
 */
export function TopicPage(props: TopicPageProps): ReactNode {
  const { place, onOpen } = props;
  const { botId, projectId, door } = place;
  const world = useWorld();
  const pair = botId !== undefined && projectId !== undefined;
  const inRange = props.topics.filter(
    (t) => (!botId || t.botId === botId) && (projectId === undefined || t.projectId === projectId),
  );
  const open = inRange.filter((t) => !t.finished);
  const finished = inRange.filter((t) => t.finished);

  const row = (topic: Topic, where: boolean): ReactNode => (
    <CrewRow
      key={topic.sessionId}
      mark={where && (door === "bot" ? <ProjectMark projectId={topic.projectId} /> : <Face botId={topic.botId} />)}
      title={topic.title}
      sub={topic.lastText && `${topic.lastFromUser ? "You: " : ""}${topic.lastText}`}
      right={<SignText sign={topic.sign} idle={formatRecentTime(topic.updatedAt)} />}
      onOpen={() => onOpen(placeOfTopic(topic, door))}
      attrs={{ "data-topic": topic.sessionId }}
    />
  );

  return (
    <div className="bs-root bs-crew-page">
      <header className="bs-chat-topbar">
        {botId ? <BotHead {...props} botId={botId} /> : projectId ? <ProjectHead {...props} projectId={projectId} /> : null}
      </header>
      <div className="bs-crew-scroll">
        <div className="bs-crew-column">
          {pair
            ? [...open].sort((a, b) => signOrder(a.sign) - signOrder(b.sign)).map((t) => row(t, false))
            : null}
          {!botId && projectId && (
            <CrewRow
              mark={<Face botId={null} size={22} />}
              title={EVERYONE_LABEL}
              sub="One conversation with all Bots of this Project"
              onOpen={() => onOpen({ kind: "everyone", projectId })}
              attrs={{ "data-action": "open-everyone" }}
            />
          )}
          {!pair &&
            groupTopics(world, open, door).map((group) => (
              <section key={`${group.botId}|${group.projectId}`} className="bs-crew-section">
                <button
                  type="button"
                  className="bs-crew-section-head"
                  data-open-pair={`${group.botId}|${group.projectId ?? ""}`}
                  onClick={() => onOpen({ kind: "page", door, botId: group.botId, projectId: group.projectId })}
                >
                  {door === "bot" ? <ProjectMark projectId={group.projectId} /> : <Face botId={group.botId} size={22} />}
                  {door === "bot" ? projectName(world, group.projectId) : botName(world, group.botId)}
                  <Icon name="chevron-right" />
                </button>
                <div className="bs-crew-indent">{group.topics.map((t) => row(t, false))}</div>
              </section>
            ))}
          {open.length === 0 && botId && (
            <p className="bs-crew-empty">
              Ask {botName(world, botId)} for something. It becomes your first topic here.
            </p>
          )}
          {finished.length > 0 && <div className="bs-crew-label">Finished</div>}
          {finished.map((t) => row(t, !pair))}
        </div>
      </div>
      {/* What waits for the user here, also when no topic shows it. */}
      <ApprovalPanel botId={botId} projectId={projectId} onReview={props.onReviewDecision} />
      <StartBox
        key={`${botId ?? ""}|${projectId === null ? "general" : (projectId ?? "")}`}
        botId={botId}
        projectId={projectId}
        door={door}
        onOpen={onOpen}
      />
    </div>
  );
}

function BotHead({ botId, place, ...props }: TopicPageProps & { botId: BotId }): ReactNode {
  const world = useWorld();
  const bot = world.getBots().find((b) => b.id === botId);
  const { projectId, door } = place;
  return (
    <div className="bs-crew-head">
      <div className="bs-crew-head-top">
        {props.onAboutBot ? (
          <button
            type="button"
            className="bs-crew-icon-btn"
            data-action="about-bot"
            title={`About ${botName(world, botId)}`}
            aria-label={`About ${botName(world, botId)}`}
            onClick={() => props.onAboutBot?.(botId)}
          >
            <Face botId={botId} size={34} />
          </button>
        ) : (
          <Face botId={botId} size={34} />
        )}
        <div className="bs-crew-text">
          <h3 className="bs-chat-heading">{botName(world, botId)}</h3>
          {projectId === undefined ? (
            bot?.role && <span className="bs-crew-sub">{bot.role}</span>
          ) : projectId === null ? (
            <span className="bs-crew-sub">{GENERAL_LABEL}, not in a Project</span>
          ) : (
            <span className="bs-crew-sub bs-where">
              <ProjectMark projectId={projectId} />
              <span className="bs-cut">{projectName(world, projectId)}</span>
            </span>
          )}
        </div>
        {projectId !== undefined && (door === "bot" || projectId === null) && (
          <button
            type="button"
            className="bs-crew-action"
            data-action="open-bot-page"
            onClick={() => props.onOpen({ kind: "page", door: "bot", botId })}
          >
            All of {botName(world, botId)}
          </button>
        )}
        {projectId && door === "project" && (
          <button
            type="button"
            className="bs-crew-action"
            data-action="open-project-page"
            onClick={() => props.onOpen({ kind: "page", door: "project", projectId })}
          >
            All of {projectName(world, projectId)}
          </button>
        )}
        {props.onAboutBot && (
          <button
            type="button"
            className="bs-crew-action"
            data-about-bot={botId}
            onClick={() => props.onAboutBot?.(botId)}
          >
            About {botName(world, botId)}
          </button>
        )}
      </div>
    </div>
  );
}

function ProjectHead({ projectId, ...props }: TopicPageProps & { projectId: ProjectId }): ReactNode {
  const world = useWorld();
  const project = world.getProjects().find((p) => p.id === projectId);
  const markRef = useRef<HTMLButtonElement>(null);
  const [picking, setPicking] = useState(false);
  if (!project) return null;
  const iconLabel = `Change the icon of ${project.name}`;
  return (
    <div className="bs-crew-head">
      <div className="bs-crew-head-top">
        <button
          ref={markRef}
          type="button"
          className="bs-crew-icon-btn"
          data-action="pick-project-icon"
          title={iconLabel}
          aria-label={iconLabel}
          aria-haspopup="dialog"
          aria-expanded={picking}
          onClick={() => setPicking(!picking)}
        >
          <ProjectMark projectId={projectId} className="bs-proj-glyph bs-proj-glyph-lg" />
        </button>
        <h3 className="bs-chat-heading">{project.name}</h3>
        <BotFaces projectId={projectId} onOpen={props.onOpen} />
        <button
          type="button"
          className="bs-crew-action"
          data-project-files={projectId}
          onClick={() => props.onOpen({ kind: "files", projectId })}
        >
          <Icon name="folder-open" />
          Files
        </button>
        {props.onAboutProject && (
          <button
            type="button"
            className="bs-crew-action"
            data-action="about-project"
            onClick={() => props.onAboutProject?.(projectId)}
          >
            About
          </button>
        )}
      </div>
      {picking && <ProjectIconPicker project={project} anchorRef={markRef} onClose={() => setPicking(false)} />}
    </div>
  );
}

