import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import { ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { Icon } from "../../ui/Icon.js";
import type { MessageHit } from "../../types.js";
import type { WorldStore } from "../../world-store.js";
import { CrewRow, Face, Where, botName } from "./parts.js";
import { crewProjects, placeOfTopic, type CrewPlace, type OpenPlace, type Topic } from "./topics.js";
import { useMessageSearch } from "./useMessageSearch.js";
import "./crew.css";

/** Results of one kind at most. */
const LIMIT = 8;

interface Hit {
  key: string;
  heading: string;
  mark: ReactNode;
  title: string;
  sub?: ReactNode;
  place: CrewPlace;
}

/** Whether each word of `query` is in `text`. */
function matches(text: string, query: string): boolean {
  const hay = text.toLowerCase();
  return query.toLowerCase().split(/\s+/).every((word) => hay.includes(word));
}

/** `text` with the names that start with `query` first. */
function byStart<T>(items: T[], name: (item: T) => string, query: string): T[] {
  const starts = (item: T): number => Number(!name(item).toLowerCase().startsWith(query.toLowerCase()));
  return [...items].sort((a, b) => starts(a) - starts(b));
}

/** A message that was found, with the conversation it is in. `null` when that is gone. */
function messageHit(world: WorldStore, topics: Topic[], hit: MessageHit): Hit | null {
  const message = { msgId: hit.msg_id };
  const topic = topics.find((t) => t.sessionId === hit.session_id);
  if (topic) {
    return {
      key: `message:${hit.msg_id}`,
      heading: "Messages",
      mark: <Face botId={topic.botId} size={22} />,
      title: hit.snippet,
      sub: (
        <>
          {topic.title} · <Where botId={topic.botId} projectId={topic.projectId} />
        </>
      ),
      place: { ...placeOfTopic(topic, "bot"), message } as CrewPlace,
    };
  }
  const { project_id: projectId } = hit;
  if (hit.session_id || !projectId || !world.getProjects().some((p) => p.id === projectId)) return null;
  return {
    key: `message:${hit.msg_id}`,
    heading: "Messages",
    mark: <Face botId={null} size={22} />,
    title: hit.snippet,
    sub: <Where botId={null} projectId={projectId} />,
    place: { kind: "everyone", projectId, message },
  };
}

/**
 * People first, then Projects, topics and messages. The last row asks Crewmate, so there is
 * always one.
 */
function searchCrew(world: WorldStore, topics: Topic[], messages: MessageHit[], query: string): Hit[] {
  const bots = byStart(
    world.getBots().filter((b) => matches(`${b.name} ${b.role ?? ""}`, query)),
    (b) => b.name,
    query,
  );
  const projects = byStart(crewProjects(world).filter((p) => matches(p.name, query)), (p) => p.name, query);
  const found = topics.filter((t) =>
    matches(`${t.title} ${botName(world, t.botId)} ${projectName(world, t.projectId)}`, query),
  );
  const inTitle = byStart(found, (t) => (matches(t.title, query) ? query : ""), query);
  const lead = world.getLeadBot();
  return [
    ...bots.slice(0, LIMIT).map((bot): Hit => ({
      key: `bot:${bot.id}`,
      heading: "Crew",
      mark: <Face botId={bot.id} size={22} />,
      title: bot.name,
      sub: bot.role,
      place: { kind: "page", door: "bot", botId: bot.id },
    })),
    ...projects.slice(0, LIMIT).map((project): Hit => ({
      key: `project:${project.id}`,
      heading: "Projects",
      mark: <ProjectMark projectId={project.id} />,
      title: project.name,
      place: { kind: "page", door: "project", projectId: project.id },
    })),
    ...inTitle.slice(0, LIMIT).map((topic): Hit => ({
      key: `topic:${topic.sessionId}`,
      heading: "Topics",
      mark: <Face botId={topic.botId} size={22} />,
      title: topic.title,
      sub: (
        <>
          <Where botId={topic.botId} projectId={topic.projectId} />
          {topic.finished && " · Finished"}
        </>
      ),
      place: placeOfTopic(topic, "bot"),
    })),
    ...messages
      .map((hit) => messageHit(world, topics, hit))
      .filter((hit): hit is Hit => hit !== null)
      .slice(0, LIMIT),
    ...(lead
      ? [
          {
            key: "ask",
            heading: "Ask",
            mark: <Face botId={lead.id} size={22} />,
            title: `Ask ${lead.name}: “${query}”`,
            place: { kind: "overview", draft: query } satisfies CrewPlace,
          },
        ]
      : []),
  ];
}

/**
 * The search at the top of the left side (also ⌘K). From the first letter the results take the
 * place of `children`, the normal content of the left side. The arrows move, Enter opens, and
 * Esc returns.
 */
export function CrewSearch(props: { topics: Topic[]; onOpen: OpenPlace; children: ReactNode }): ReactNode {
  const world = useWorld();
  const inputRef = useRef<HTMLInputElement>(null);
  const [text, setText] = useState("");
  const [active, setActive] = useState(0);
  const query = text.trim();
  const messages = useMessageSearch(query);
  const hits = query ? searchCrew(world, props.topics, messages, query) : [];
  const activeIndex = Math.min(active, hits.length - 1);

  useEffect(() => {
    const onKeyDown = (ev: globalThis.KeyboardEvent): void => {
      if (!(ev.metaKey || ev.ctrlKey) || ev.altKey || ev.shiftKey || ev.key.toLowerCase() !== "k") return;
      ev.preventDefault();
      inputRef.current?.focus();
      inputRef.current?.select();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  function open(hit: Hit): void {
    setText("");
    inputRef.current?.blur();
    props.onOpen(hit.place);
  }

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.nativeEvent.isComposing) return;
    if (ev.key === "Escape") {
      ev.preventDefault();
      setText("");
      inputRef.current?.blur();
    } else if ((ev.key === "ArrowDown" || ev.key === "ArrowUp") && hits.length > 0) {
      ev.preventDefault();
      setActive((activeIndex + (ev.key === "ArrowDown" ? 1 : hits.length - 1)) % hits.length);
    } else if (ev.key === "Enter" && hits[activeIndex]) {
      ev.preventDefault();
      open(hits[activeIndex]);
    }
  }

  return (
    <>
      <label className="bs-crew-search">
        <Icon name="search" />
        <input
          ref={inputRef}
          type="search"
          placeholder="Search"
          aria-label="Search"
          data-field="crew-search"
          autoComplete="off"
          spellCheck={false}
          value={text}
          onChange={(ev) => {
            setText(ev.target.value);
            setActive(0);
          }}
          onKeyDown={onKeyDown}
        />
        {!text && <kbd>⌘K</kbd>}
      </label>
      {query ? (
        <div className="bs-crew-results" role="listbox" aria-label="Search results">
          {hits.map((hit, index) => (
            <div key={hit.key} role="presentation">
              {hit.heading !== hits[index - 1]?.heading && <div className="bs-crew-label">{hit.heading}</div>}
              <CrewRow
                mark={hit.mark}
                title={hit.title}
                sub={hit.sub}
                active={index === activeIndex}
                onOpen={() => open(hit)}
                attrs={{ "data-hit": hit.key, role: "option", "aria-selected": index === activeIndex }}
              />
            </div>
          ))}
        </div>
      ) : (
        props.children
      )}
    </>
  );
}
