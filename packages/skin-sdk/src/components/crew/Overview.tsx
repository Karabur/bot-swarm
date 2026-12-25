import { useRef, useState, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import type { SessionId, WorldSession } from "../../types.js";
import { useApprovals } from "../approvals/approvals-store.js";
import { formatRecentTime } from "../files/files-utils.js";
import { CrewRow, Face, SignText, Where, botName } from "./parts.js";
import { StartBox } from "./StartBox.js";
import {
  openWork,
  placeOfTopic,
  type OpenPlace,
  type Topic,
} from "./topics.js";
import "./crew.css";

/** Quiet topics in "Latest". */
const LATEST = 5;

const EXAMPLES = [
  "What needs my attention this week?",
  "Plan a free weekend for the family",
  "Find a film for tonight",
];

/**
 * The first view: who needs a decision, who works on what, and the latest topics. It shows
 * signs, not content: a click goes to the topic, and the user answers there. The box writes to
 * Crewmate, or to anyone.
 */
export function Overview(props: {
  topics: Topic[];
  onOpen: OpenPlace;
  /** Text for the box ("Ask Crewmate" in the search). */
  draft?: string;
  /** Opens a Task or a routine that belongs to no topic. */
  onInspectSession?: (sessionId: SessionId) => void;
}): ReactNode {
  const { topics, onOpen } = props;
  const world = useWorld();
  const approvals = useApprovals();
  const pageRef = useRef<HTMLDivElement>(null);
  const [example, setExample] = useState<{ id: number; text: string } | null>(null);
  const insert = example ?? (props.draft ? { id: 0, text: props.draft } : null);

  const work = openWork(world, topics, approvals);
  const latest = work.quiet.slice(0, LATEST);
  const workingCount = work.working.length + work.otherWorking.length;
  const lead = world.getLeadBot();

  const topicRow = (topic: Topic): ReactNode => (
    <CrewRow
      key={topic.sessionId}
      mark={<Face botId={topic.botId} size={28} />}
      title={topic.title}
      sub={<Where botId={topic.botId} projectId={topic.projectId} />}
      right={<SignText sign={topic.sign} idle={formatRecentTime(topic.updatedAt)} />}
      onOpen={() => onOpen(placeOfTopic(topic, "bot"))}
      attrs={{ "data-topic": topic.sessionId }}
    />
  );
  const sessionRow = (session: WorldSession): ReactNode => (
    <CrewRow
      key={session.id}
      mark={<Face botId={session.bot_id ?? null} size={28} />}
      title={session.title}
      sub={session.bot_id && <Where botId={session.bot_id} projectId={session.project_id ?? null} />}
      right={<SignText sign={session.state === "waiting_input" ? "needs" : "working"} />}
      onOpen={() => props.onInspectSession?.(session.id)}
      attrs={{ "data-session": session.id }}
    />
  );

  return (
    <div className="bs-root bs-crew-page" ref={pageRef} data-testid="overview">
      <div className="bs-crew-scroll">
        <div className="bs-crew-column">
          {topics.length === 0 && work.waitingCount + workingCount === 0 && lead ? (
            <>
              <h2 className="bs-crew-hello">Hello. What do you need?</h2>
              <p className="bs-crew-empty">
                {lead.name} finds the right Bot for you. Write what you need, or start with an example.
              </p>
              {EXAMPLES.map((text) => (
                <CrewRow
                  key={text}
                  title={text}
                  onOpen={() => setExample((prev) => ({ id: (prev?.id ?? 0) + 1, text }))}
                  attrs={{ "data-action": "use-example" }}
                />
              ))}
            </>
          ) : (
            <h2 className="bs-crew-hello">
              {work.waitingCount === 0
                ? "Nothing waits for you"
                : `${work.waitingCount === 1 ? "One decision waits" : `${work.waitingCount} decisions wait`} for you`}
            </h2>
          )}
          {work.waiting.map(topicRow)}
          {work.loose.map((item) => (
            <CrewRow
              key={`${item.botId}|${item.projectId}`}
              mark={<Face botId={item.botId} size={28} />}
              title={`${botName(world, item.botId)} asks you something`}
              sub={<Where botId={item.botId} projectId={item.projectId} />}
              right={<SignText sign="needs" />}
              onOpen={() => onOpen(item.place)}
              attrs={{ "data-decision": `${item.botId ?? ""}|${item.projectId ?? ""}` }}
            />
          ))}
          {work.otherWaiting.map(sessionRow)}
          {workingCount > 0 && <div className="bs-crew-label">Working now</div>}
          {work.working.map(topicRow)}
          {work.otherWorking.map(sessionRow)}
          {latest.length > 0 && <div className="bs-crew-label">Latest</div>}
          {latest.map(topicRow)}
        </div>
      </div>
      {/* A question from the search starts a new box with its text. */}
      <StartBox key={props.draft ?? ""} door="bot" onOpen={onOpen} insert={insert} containerRef={pageRef} />
    </div>
  );
}
