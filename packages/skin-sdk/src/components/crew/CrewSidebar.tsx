import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type Ref } from "react";
import { useReorder, type Reorder } from "../../hooks/useReorder.js";
import { useStoredState } from "../../hooks/useStoredState.js";
import { useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId, SelectedProjectFile, WorldBot, WorldProject } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { errorMessage } from "../../utils/errors.js";
import { ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { EVERYONE_LABEL } from "../../utils/channels.js";
import { ApprovalBadge } from "../approvals/ApprovalBadge.js";
import { useApprovals } from "../approvals/approvals-store.js";
import { ProjectFilesPopover } from "../files/ProjectFilesPopover.js";
import { CrewSearch } from "./CrewSearch.js";
import { TargetMenu } from "./TargetMenu.js";
import { Face, Sign, botName } from "./parts.js";
import { targetOptions } from "./start-topic.js";
import {
  bestSign,
  countLabel,
  crewProjects,
  groupTopics,
  NEW_TOPIC_LABEL,
  openWork,
  placeOfTopic,
  projectBotGroups,
  type CrewPlace,
  type Door,
  type OpenPlace,
  type Topic,
  type TopicGroup,
} from "./topics.js";
import { useFinishTopic } from "./useCrewTopics.js";
import "./crew.css";

export interface CrewSidebarProps {
  /** Every topic (`useCrewTopics`). */
  topics: Topic[];
  /** Where the user is. Its row is selected. */
  place: CrewPlace;
  onOpen: OpenPlace;
  onCreateProject?: () => void;
  /** Opens the quick file list of a Project (⌘P). Change `id` for each press. */
  quickFiles?: { id: number; projectId: ProjectId } | null;
  onInsertFilePath?: (insertPath: string, file: SelectedProjectFile, projectId: ProjectId) => void;
  onManageContext?: (projectId: ProjectId) => void;
}

/**
 * What the user opened and closed: `bot:<id>` and `project:<id>` are lists (`true`: open), and
 * `bot:<id>/<project>` and `project:<id>/<bot>` are groups (`true`: one line).
 */
type ListState = Readonly<Record<string, boolean>>;

interface Lists {
  state: ListState;
  set: (key: string, value: boolean) => void;
}

/** At first the lists of the Bots are open, and those of the Projects are closed. */
function isListOpen(lists: Lists, door: Door, id: string): boolean {
  return lists.state[`${door}:${id}`] ?? door === "bot";
}

/** The row under which `place` is: the Bot or the Project of the door the user came through. */
function ownerOf(place: CrewPlace): { door: Door; id: string } | null {
  if (place.kind === "overview") return null;
  if (place.kind === "everyone" || place.kind === "files") return { door: "project", id: place.projectId };
  const id = place.door === "bot" ? place.botId : place.projectId;
  return id ? { door: place.door, id } : null;
}

/**
 * The left side: search, the Overview, and a two-icon switcher between Bots and Projects. Under
 * each Bot is one flat list of its open topics (topics of the same Project stay together and can
 * become one line). Under each Project are Everyone and every Bot in that Project (each opens
 * that Bot in the Project, with its open topics underneath). The two doors show the same topics;
 * a row is selected only on the side it was opened from. A list opens when the user opens
 * something in it, and never closes by itself. The user drags a Bot or a Project to another place
 * (or ⌥↑, ⌥↓); activity never moves them.
 */
export function CrewSidebar(props: CrewSidebarProps): ReactNode {
  const { place, onOpen, topics } = props;
  const world = useWorld();
  const approvals = useApprovals();
  const [state, setState] = useStoredState<ListState>("bs-crew-lists", {});
  const [storedView, setStoredView] = useStoredState<Door | null>("bs-crew-view", null);
  const lists: Lists = { state, set: (key, value) => setState({ ...state, [key]: value }) };
  const { finish, error: finishError } = useFinishTopic();
  const [orderError, setOrderError] = useState<string | null>(null);
  const error = finishError ?? orderError;

  const navRef = useRef<HTMLElement>(null);
  const botsTabRef = useRef<HTMLButtonElement>(null);
  const projectsTabRef = useRef<HTMLButtonElement>(null);
  const projectRowsRef = useRef<Map<ProjectId, HTMLButtonElement>>(new Map());
  const quickFilesAnchorRef = useRef<HTMLElement | null>(null);
  const lastQuickFilesId = useRef<number | undefined>(undefined);
  const [quickFilesProjectId, setQuickFilesProjectId] = useState<ProjectId | null>(null);

  const owner = ownerOf(place);
  const view: Door =
    storedView === "bot" || storedView === "project" ? storedView : (owner?.door ?? "bot");
  const placeKey = JSON.stringify(place);
  const prevPlaceKey = useRef(placeKey);
  useEffect(() => {
    const placeChanged = prevPlaceKey.current !== placeKey;
    prevPlaceKey.current = placeKey;
    const next: Record<string, boolean> = {};
    if (owner && !isListOpen(lists, owner.door, owner.id)) next[`${owner.door}:${owner.id}`] = true;
    if (place.kind === "topic" && place.door === "project" && place.projectId) {
      const foldKey = `project:${place.projectId}/${place.botId}`;
      if (lists.state[foldKey] === true) next[foldKey] = false;
    }
    if (Object.keys(next).length > 0) setState({ ...state, ...next });
    if (placeChanged && owner && view !== owner.door) {
      setStoredView(owner.door);
    }
  }, [placeKey]);

  useEffect(() => {
    const qf = props.quickFiles;
    if (!qf || qf.id === lastQuickFilesId.current) return;
    lastQuickFilesId.current = qf.id;
    setQuickFilesProjectId((prev) => (prev === qf.projectId ? null : qf.projectId));
  }, [props.quickFiles]);

  const open = topics.filter((t) => !t.finished);
  const waiting = openWork(world, topics, approvals).waitingCount;
  const common = { place, onOpen, lists, onFinish: finish };

  const bots = world.getBots();
  const projects = crewProjects(world);
  const saveOrder = (order: { bots?: BotId[]; projects?: ProjectId[] }): void => {
    setOrderError(null);
    world.setOrder(order).catch((err: unknown) => setOrderError(`Cannot save the order: ${errorMessage(err)}`));
  };
  const botOrder = useReorder(bots.map((b) => b.id), (ids) => saveOrder({ bots: ids }));
  const projectOrder = useReorder(projects.map((p) => p.id), (ids) => saveOrder({ projects: ids }));

  const onViewKeyDown = (ev: KeyboardEvent<HTMLDivElement>): void => {
    if (ev.key !== "ArrowLeft" && ev.key !== "ArrowRight") return;
    ev.preventDefault();
    const next: Door = view === "bot" ? "project" : "bot";
    setStoredView(next);
    (next === "bot" ? botsTabRef : projectsTabRef).current?.focus();
  };

  const quickFilesProject =
    quickFilesProjectId ? (projects.find((p) => p.id === quickFilesProjectId) ?? null) : null;
  if (quickFilesProject) {
    quickFilesAnchorRef.current =
      (view === "project" ? projectRowsRef.current.get(quickFilesProject.id) : undefined) ??
      projectsTabRef.current ??
      navRef.current;
  }

  return (
    <nav ref={navRef} className="bs-root bs-crew" aria-label="Crew and Projects">
      <CrewSearch topics={topics} onOpen={onOpen}>
        <button
          type="button"
          className="bs-crew-line-btn"
          data-action="open-overview"
          data-selected={place.kind === "overview"}
          aria-current={place.kind === "overview" ? "page" : undefined}
          onClick={() => onOpen({ kind: "overview" })}
        >
          <span className="bs-crew-slot">
            <Icon name="list-todo" />
          </span>
          <span className="bs-crew-name">Overview</span>
          {waiting > 0 && (
            <span className="bs-approval-badge" aria-label={`${waiting} need you`} title={`${waiting} need you`}>
              {waiting}
            </span>
          )}
        </button>

        <div className="bs-crew-views" role="tablist" aria-label="Sidebar view" onKeyDown={onViewKeyDown}>
          <button
            ref={botsTabRef}
            type="button"
            role="tab"
            className="bs-crew-view-btn"
            data-sidebar-view="bot"
            aria-selected={view === "bot"}
            aria-label="Bots"
            title="Bots"
            onClick={() => setStoredView("bot")}
          >
            <Icon name="bot" />
          </button>
          <button
            ref={projectsTabRef}
            type="button"
            role="tab"
            className="bs-crew-view-btn"
            data-sidebar-view="project"
            aria-selected={view === "project"}
            aria-label="Projects"
            title="Projects"
            onClick={() => setStoredView("project")}
          >
            <Icon name="folder" />
          </button>
        </div>

        {view === "bot" ? (
          <>
            <div className="bs-crew-label">Bots</div>
            {bots.length === 0 && <div className="bs-crew-empty">Nobody here yet.</div>}
            {bots.map((bot) => (
              <BotEntry
                key={bot.id}
                bot={bot}
                topics={open.filter((t) => t.botId === bot.id)}
                order={botOrder}
                {...common}
              />
            ))}
          </>
        ) : (
          <>
            <div className="bs-crew-label">
              <span>Projects</span>
              {props.onCreateProject && (
                <button
                  type="button"
                  className="bs-crew-toggle"
                  data-action="toggle-create"
                  title="New Project"
                  aria-label="New Project"
                  onClick={props.onCreateProject}
                >
                  <Icon name="plus" />
                </button>
              )}
            </div>
            {projects.length === 0 && <div className="bs-crew-empty">No Projects yet.</div>}
            {projects.map((project) => (
              <ProjectEntry
                key={project.id}
                project={project}
                topics={open.filter((t) => t.projectId === project.id)}
                rowRef={(el) => {
                  if (el) projectRowsRef.current.set(project.id, el);
                  else projectRowsRef.current.delete(project.id);
                }}
                order={projectOrder}
                {...common}
              />
            ))}
          </>
        )}
        {error && (
          <div className="bs-error" role="alert">
            {error}
          </div>
        )}
      </CrewSearch>
      {quickFilesProject && (
        <ProjectFilesPopover
          projectId={quickFilesProject.id}
          projectName={quickFilesProject.name}
          anchorRef={quickFilesAnchorRef}
          onOpenFiles={(projectId, file) => onOpen({ kind: "files", projectId, file: file ?? null })}
          onInsertFilePath={props.onInsertFilePath}
          onManageContext={props.onManageContext}
          onClose={() => setQuickFilesProjectId(null)}
        />
      )}
    </nav>
  );
}

interface EntryProps {
  topics: Topic[];
  place: CrewPlace;
  onOpen: OpenPlace;
  lists: Lists;
  onFinish: (topic: Topic) => void;
}

/**
 * Whether the row of a Bot is selected: its page is open, or something of it is open that has
 * no row of its own in the list now (a closed list, a finished topic).
 */
function botEntrySelected(place: CrewPlace, id: BotId, topics: Topic[], listOpen: boolean): boolean {
  const owner = ownerOf(place);
  if (owner?.door !== "bot" || owner.id !== id) return false;
  if (!listOpen) return true;
  if (place.kind === "topic") return !topics.some((t) => t.sessionId === place.sessionId);
  return place.kind === "page" && place.projectId === undefined;
}

/**
 * Whether the row of a Project is selected: its page or Files is open, its list is closed, or
 * its active Bot is not listed under the Project.
 */
function projectEntrySelected(
  place: CrewPlace,
  id: ProjectId,
  botIds: ReadonlySet<BotId>,
  listOpen: boolean,
): boolean {
  const owner = ownerOf(place);
  if (owner?.door !== "project" || owner.id !== id) return false;
  if (!listOpen || place.kind === "files") return true;
  if (place.kind === "everyone") return false;
  if (place.kind === "topic") return !botIds.has(place.botId);
  return place.kind === "page" && (!place.botId || !botIds.has(place.botId));
}

function BotEntry({ bot, order, ...props }: EntryProps & { bot: WorldBot; order: Reorder }): ReactNode {
  const { topics } = props;
  const world = useWorld();
  const newTopicRef = useRef<HTMLButtonElement>(null);
  const [pickingNewTopic, setPickingNewTopic] = useState(false);
  const open = isListOpen(props.lists, "bot", bot.id);
  const shown = open && topics.length > 0;
  const hasProjectChoices = targetOptions(world, { botId: bot.id }).length > 1;
  const onNewTopicClick = (): void => {
    if (!hasProjectChoices) {
      props.onOpen({ kind: "page", door: "bot", botId: bot.id, projectId: null });
      return;
    }
    setPickingNewTopic((now) => !now);
  };
  return (
    <div className="bs-crew-entry" data-bot-group={bot.id} {...order.entryProps(bot.id)}>
      <EntryRow
        order={order}
        door="bot"
        id={bot.id}
        name={bot.name}
        mark={<Face botId={bot.id} size={26} />}
        status={shown ? undefined : <BotStatus bot={bot} topics={topics} />}
        right={<ApprovalBadge bot_id={bot.id} />}
        action={
          <button
            ref={newTopicRef}
            type="button"
            className="bs-crew-toggle bs-crew-new-topic"
            data-new-topic={bot.id}
            title={NEW_TOPIC_LABEL}
            aria-label={`${NEW_TOPIC_LABEL} with ${bot.name}`}
            aria-haspopup={hasProjectChoices ? "dialog" : undefined}
            aria-expanded={hasProjectChoices ? pickingNewTopic : undefined}
            onClick={onNewTopicClick}
          >
            <Icon name="message-square-plus" />
          </button>
        }
        selected={botEntrySelected(props.place, bot.id, topics, open)}
        hasList={topics.length > 0}
        open={open}
        onToggle={() => props.lists.set(`bot:${bot.id}`, !open)}
        onOpen={() => props.onOpen({ kind: "page", door: "bot", botId: bot.id })}
      />
      {pickingNewTopic && (
        <TargetMenu
          subject={{ botId: bot.id }}
          anchorRef={newTopicRef}
          label="Choose a Project"
          placement="beside"
          onPick={(next) =>
            props.onOpen({ kind: "page", door: "bot", botId: bot.id, projectId: next.projectId })
          }
          onClose={() => setPickingNewTopic(false)}
        />
      )}
      {shown && <BotTopicLines botId={bot.id} label={`Topics with ${bot.name}`} {...props} />}
    </div>
  );
}

/** What a Bot does now, in plain words. */
function BotStatus({ bot, topics }: { bot: WorldBot; topics: Topic[] }): ReactNode {
  const world = useWorld();
  const sign = bestSign(topics);
  const { state } = world.getBotAggregateState(bot.id);
  const waiting = bot.activity === "waiting";
  if (sign === "needs" || state === "needs_input") return <span data-sign="needs">Needs you</span>;
  if (sign === "working") {
    const title = topics.find((t) => t.sign === "working")?.title;
    return `${waiting ? "Waiting" : "Working"}: ${title}`;
  }
  if (state === "paused") return "Paused";
  if (state === "working") return waiting ? "Waiting" : "Working";
  return topics.length > 0 ? countLabel(topics.length, "topic") : "Free";
}

function ProjectEntry({
  project,
  rowRef,
  order,
  ...props
}: EntryProps & {
  project: WorldProject;
  order: Reorder;
  rowRef?: Ref<HTMLButtonElement>;
}): ReactNode {
  const { topics, place, onOpen } = props;
  const world = useWorld();

  const open = isListOpen(props.lists, "project", project.id);
  const everyone = place.kind === "everyone" && place.projectId === project.id;
  const botGroups = projectBotGroups(world, project.id, topics);
  const botIds = new Set(botGroups.map((g) => g.botId));
  return (
    <div className="bs-crew-entry" data-project-group={project.id} {...order.entryProps(project.id)}>
      <EntryRow
        order={order}
        door="project"
        id={project.id}
        name={project.name}
        mark={
          <span className="bs-crew-slot">
            <ProjectMark projectId={project.id} />
          </span>
        }
        right={
          <>
            {project.pending_config_trust && <span className="bs-badge">review</span>}
            {!open && topics.length > 0 && <span className="bs-crew-count">{topics.length}</span>}
            {!open && <Sign sign={bestSign(topics)} />}
            <ApprovalBadge project_id={project.id} />
          </>
        }
        selected={projectEntrySelected(place, project.id, botIds, open)}
        hasList
        open={open}
        rowRef={rowRef}
        onToggle={() => props.lists.set(`project:${project.id}`, !open)}
        onOpen={() => onOpen({ kind: "page", door: "project", projectId: project.id })}
      />
      {open && (
        <div className="bs-crew-topics" role="group" aria-label={`Bots and topics of ${project.name}`}>
          <div className="bs-crew-line">
            <button
              type="button"
              className="bs-crew-line-btn bs-crew-sub-line"
              data-action="open-everyone"
              data-selected={everyone}
              aria-current={everyone ? "page" : undefined}
              onClick={() => onOpen({ kind: "everyone", projectId: project.id })}
            >
              <span className="bs-crew-mark">
                <Face botId={null} size={18} />
              </span>
              <span className="bs-crew-name">{EVERYONE_LABEL}</span>
            </button>
            <span className="bs-crew-toggle-space" />
          </div>
          {botGroups.map((group) => (
            <ProjectBotLines key={group.botId} projectId={project.id} group={group} {...props} />
          ))}
        </div>
      )}
    </div>
  );
}

/** The row of a Bot or a Project, with the button that opens and closes its list. */
function EntryRow(props: {
  door: Door;
  id: string;
  name: string;
  mark: ReactNode;
  status?: ReactNode;
  right?: ReactNode;
  action?: ReactNode;
  selected: boolean;
  hasList: boolean;
  open: boolean;
  rowRef?: Ref<HTMLButtonElement>;
  order: Reorder;
  onToggle: () => void;
  onOpen: () => void;
}): ReactNode {
  return (
    <div className="bs-crew-line">
      <button
        ref={props.rowRef}
        type="button"
        className="bs-crew-line-btn"
        {...{ [`data-${props.door}-id`]: props.id }}
        data-selected={props.selected}
        aria-current={props.selected ? "page" : undefined}
        title={props.name}
        onClick={props.onOpen}
        {...props.order.rowProps(props.id)}
      >
        {props.mark}
        <span className="bs-crew-text">
          <span className="bs-crew-name">{props.name}</span>
          {props.status && <span className="bs-crew-sub">{props.status}</span>}
        </span>
        {props.right}
      </button>
      {props.action}
      {props.hasList ? (
        <Toggle
          open={props.open}
          label={`${props.open ? "Hide" : "Show"} ${props.door === "project" ? "the Bots and topics" : "the topics"} of ${props.name}`}
          attrs={{ "data-toggle-list": `${props.door}:${props.id}` }}
          onToggle={props.onToggle}
        />
      ) : (
        <span className="bs-crew-toggle-space" />
      )}
    </div>
  );
}

function Toggle(props: {
  open: boolean;
  label: string;
  attrs: Record<string, string>;
  onToggle: () => void;
}): ReactNode {
  return (
    <button
      type="button"
      className="bs-crew-toggle"
      aria-expanded={props.open}
      aria-label={props.label}
      title={props.label}
      onClick={props.onToggle}
      {...props.attrs}
    >
      <Icon name={props.open ? "chevron-down" : "chevron-right"} />
    </button>
  );
}

/**
 * One Bot under a Project: always a clickable row that opens that Bot in the Project, with its
 * open topics underneath (foldable when there are any).
 */
function ProjectBotLines(props: EntryProps & { projectId: ProjectId; group: TopicGroup }): ReactNode {
  const { group, projectId, place, onOpen, lists } = props;
  const { botId, topics } = group;
  const world = useWorld();
  const approvals = useApprovals();
  const name = botName(world, botId);
  const foldKey = `project:${projectId}/${botId}`;
  const hasTopics = topics.length > 0;
  const folded = hasTopics && lists.state[foldKey] === true;
  const looseNeeds =
    !hasTopics &&
    approvals.waiting.some((item) => item.bot_id === botId && (!item.project_id || item.project_id === projectId));
  const botSign = bestSign(topics) ?? (looseNeeds ? "needs" : null);
  const openTopicId =
    place.kind === "topic" && place.door === "project" && place.projectId === projectId && place.botId === botId
      ? place.sessionId
      : undefined;
  const topicShown = openTopicId !== undefined && !folded && topics.some((t) => t.sessionId === openTopicId);
  const botSelected =
    (place.kind === "page" && place.door === "project" && place.projectId === projectId && place.botId === botId) ||
    (openTopicId !== undefined && !topicShown);

  return (
    <>
      <div className="bs-crew-line">
        <button
          type="button"
          className="bs-crew-line-btn bs-crew-sub-line"
          data-project-bot={botId}
          data-selected={botSelected}
          aria-current={botSelected ? "page" : undefined}
          title={hasTopics ? `${name}: ${countLabel(topics.length, "topic")}` : name}
          onClick={() => onOpen({ kind: "page", door: "project", botId, projectId })}
        >
          <span className="bs-crew-mark">
            <Face botId={botId} size={18} />
          </span>
          <span className="bs-crew-name">{name}</span>
          {folded && <span className="bs-crew-count">{topics.length}</span>}
          {(folded || !hasTopics) && <Sign sign={botSign} />}
        </button>
        <button
          type="button"
          className="bs-crew-toggle bs-crew-new-topic"
          data-new-topic={`${projectId}:${botId}`}
          title={NEW_TOPIC_LABEL}
          aria-label={`${NEW_TOPIC_LABEL} with ${name} in ${projectName(world, projectId)}`}
          onClick={() => onOpen({ kind: "page", door: "project", botId, projectId })}
        >
          <Icon name="message-square-plus" />
        </button>
        {hasTopics ? (
          <Toggle
            open={!folded}
            label={folded ? `Show ${countLabel(topics.length, "topic")}: ${name}` : `Hide the topics of ${name}`}
            attrs={{ "data-toggle-group": foldKey }}
            onToggle={() => lists.set(foldKey, !folded)}
          />
        ) : (
          <span className="bs-crew-toggle-space" />
        )}
      </div>
      {!folded &&
        topics.map((topic) => (
          <div key={topic.sessionId} className="bs-crew-line">
            <button
              type="button"
              className="bs-crew-line-btn bs-crew-nested-line"
              data-chat-session-id={topic.sessionId}
              data-selected={topic.sessionId === openTopicId}
              aria-current={topic.sessionId === openTopicId ? "page" : undefined}
              title={`${topic.title} · ${name}`}
              onClick={() => onOpen(placeOfTopic(topic, "project"))}
            >
              <span className="bs-crew-name">{topic.title}</span>
              <Sign sign={topic.sign} />
            </button>
            <FinishTopicButton topic={topic} onFinish={props.onFinish} />
            <span className="bs-crew-toggle-space" />
          </div>
        ))}
    </>
  );
}

function FinishTopicButton({ topic, onFinish }: { topic: Topic; onFinish: (topic: Topic) => void }): ReactNode {
  if (topic.busy || topic.sign) return null;
  return (
    <button
      type="button"
      className="bs-crew-toggle bs-crew-finish"
      data-finish-chat={topic.sessionId}
      title="Finish topic"
      aria-label={`Finish topic: ${topic.title}`}
      onClick={() => onFinish(topic)}
    >
      <Icon name="circle-check" />
    </button>
  );
}

/** The flat list of topics under a Bot. */
function BotTopicLines(props: EntryProps & { botId: BotId; label: string }): ReactNode {
  const world = useWorld();
  return (
    <div className="bs-crew-topics" role="group" aria-label={props.label}>
      {groupTopics(world, props.topics, "bot").map((group) => (
        <BotGroupLines key={`${group.botId}|${group.projectId}`} group={group} {...props} />
      ))}
    </div>
  );
}

/** The topics of one Bot in one Project: a row for each, or one line for all of them. */
function BotGroupLines(props: EntryProps & { botId: BotId; group: TopicGroup }): ReactNode {
  const { group, place, onOpen, lists } = props;
  const { botId, projectId, topics } = group;
  const world = useWorld();
  const name = projectName(world, projectId);
  const mark = (
    <span className="bs-crew-mark">
      <ProjectMark projectId={projectId} />
    </span>
  );
  const foldKey = `bot:${props.botId}/${projectId ?? ""}`;
  const many = topics.length > 1;
  const folded = many && lists.state[foldKey] === true;
  const openId = place.kind === "topic" && place.door === "bot" ? place.sessionId : undefined;
  const toggle = many ? (
    <Toggle
      open={!folded}
      label={folded ? `Show ${countLabel(topics.length, "topic")}: ${name}` : `Show ${name} as one line`}
      attrs={{ "data-toggle-group": foldKey }}
      onToggle={() => lists.set(foldKey, !folded)}
    />
  ) : (
    <span className="bs-crew-toggle-space" />
  );

  if (folded) {
    const selected =
      topics.some((t) => t.sessionId === openId) ||
      (place.kind === "page" && place.door === "bot" && place.botId === botId && place.projectId === projectId);
    return (
      <div className="bs-crew-line">
        <button
          type="button"
          className="bs-crew-line-btn bs-crew-sub-line"
          data-group-line={foldKey}
          data-selected={selected}
          aria-current={selected ? "page" : undefined}
          title={`${name}: ${countLabel(topics.length, "topic")}`}
          onClick={() => onOpen({ kind: "page", door: "bot", botId, projectId })}
        >
          {mark}
          <span className="bs-crew-name">{name}</span>
          <span className="bs-crew-count">{topics.length}</span>
          <Sign sign={bestSign(topics)} />
        </button>
        {toggle}
      </div>
    );
  }
  return topics.map((topic, index) => (
    <div key={topic.sessionId} className="bs-crew-line">
      <button
        type="button"
        className="bs-crew-line-btn bs-crew-sub-line"
        data-chat-session-id={topic.sessionId}
        data-selected={topic.sessionId === openId}
        aria-current={topic.sessionId === openId ? "page" : undefined}
        title={`${topic.title} · ${name}`}
        onClick={() => onOpen(placeOfTopic(topic, "bot"))}
      >
        {mark}
        <span className="bs-crew-name">{topic.title}</span>
        <Sign sign={topic.sign} />
      </button>
      <FinishTopicButton topic={topic} onFinish={props.onFinish} />
      {index === 0 ? toggle : <span className="bs-crew-toggle-space" />}
    </div>
  ));
}
