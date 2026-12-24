import { useState, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { BotId } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { GENERAL_LABEL, ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { EVERYONE_LABEL } from "../../utils/channels.js";
import { Face, botName } from "./parts.js";
import { TopicTitle } from "./TopicTitle.js";
import { NEW_TOPIC_LABEL, countLabel, type CrewPlace, type OpenPlace, type Topic } from "./topics.js";
import { useFinishTopic } from "./useCrewTopics.js";
import "./crew.css";

/**
 * The top of a conversation (`header` of `<ChatPane>`): its title, which a click changes, and
 * under it the Bot, the Project and the number of topics here. Each is a link to its page, one
 * step wider.
 */
export function TopicHeader(props: {
  place: Extract<CrewPlace, { kind: "topic" | "everyone" }>;
  topics: Topic[];
  onOpen: OpenPlace;
  /** A click on the face of the Bot: who they are and how they work. */
  onAboutBot?: (botId: BotId) => void;
}): ReactNode {
  const { place, topics, onOpen, onAboutBot } = props;
  const world = useWorld();
  const { finish, error: finishError } = useFinishTopic();
  const [titleError, setTitleError] = useState<string | null>(null);
  const error = titleError ?? finishError;
  const { projectId } = place;
  const projectLink =
    projectId === null ? (
      <span className="bs-crew-chip" data-static="true">
        <ProjectMark projectId={null} />
        {GENERAL_LABEL}
      </span>
    ) : (
      <button
        type="button"
        className="bs-crew-chip"
        data-action="open-project-page"
        onClick={() => onOpen({ kind: "page", door: "project", projectId })}
      >
        <ProjectMark projectId={projectId} />
        <span className="bs-cut">{projectName(world, projectId)}</span>
      </button>
    );

  if (place.kind === "everyone") {
    return (
      <div className="bs-crew-head">
        <div className="bs-crew-head-top">
          <h3 className="bs-chat-heading">{EVERYONE_LABEL}</h3>
        </div>
        <div className="bs-crew-links">
          {projectLink}
          <BotFaces projectId={place.projectId} onOpen={onOpen} />
        </div>
      </div>
    );
  }

  const { botId, door } = place;
  const topic = topics.find((t) => t.sessionId === place.sessionId);
  const here = topics.filter((t) => !t.finished && t.botId === botId && t.projectId === projectId).length;
  const openPair = (): void => onOpen({ kind: "page", door, botId, projectId });
  return (
    <div className="bs-crew-head">
      <div className="bs-crew-head-top">
        {topic ? (
          <TopicTitle key={topic.sessionId} topic={topic} onError={setTitleError} />
        ) : (
          <h3 className="bs-chat-heading">{NEW_TOPIC_LABEL}</h3>
        )}
        <button type="button" className="bs-crew-action" data-action="new-topic" onClick={openPair}>
          <Icon name="plus" />
          {NEW_TOPIC_LABEL}
        </button>
        {topic && !topic.finished && (
          <button
            type="button"
            className="bs-crew-action"
            data-action="finish-topic"
            disabled={topic.busy}
            title={topic.busy ? "Stop the work in this topic to finish it" : "Finish this topic"}
            onClick={() => finish(topic)}
          >
            <Icon name="circle-check" />
            Finish
          </button>
        )}
      </div>
      <div className="bs-crew-links">
        {onAboutBot && (
          <button
            type="button"
            className="bs-crew-face-btn"
            data-action="about-bot"
            title={`About ${botName(world, botId)}`}
            aria-label={`About ${botName(world, botId)}`}
            onClick={() => onAboutBot(botId)}
          >
            <Face botId={botId} size={20} />
          </button>
        )}
        <button
          type="button"
          className="bs-crew-chip"
          data-action="open-bot-page"
          onClick={() => onOpen({ kind: "page", door: "bot", botId })}
        >
          {!onAboutBot && <Face botId={botId} size={20} />}
          <span className="bs-cut">{botName(world, botId)}</span>
        </button>
        {projectLink}
        {here > 1 && (
          <button type="button" className="bs-crew-chip" data-action="open-pair-page" onClick={openPair}>
            {countLabel(here, "topic")} here
          </button>
        )}
      </div>
      {error && (
        <div className="bs-error" role="alert">
          {error}
        </div>
      )}
    </div>
  );
}

/** The faces of the Bots of a Project. A click opens that Bot in the Project. */
export function BotFaces({ projectId, onOpen }: { projectId: string; onOpen: OpenPlace }): ReactNode {
  const world = useWorld();
  return (
    <span className="bs-crew-faces">
      {world.getBots(projectId).map((bot) => (
        <button
          key={bot.id}
          type="button"
          className="bs-crew-face-btn"
          data-face-of={bot.id}
          title={bot.name}
          aria-label={`${bot.name} in ${projectName(world, projectId)}`}
          onClick={() => onOpen({ kind: "page", door: "project", botId: bot.id, projectId })}
        >
          <Face botId={bot.id} size={24} />
        </button>
      ))}
    </span>
  );
}
