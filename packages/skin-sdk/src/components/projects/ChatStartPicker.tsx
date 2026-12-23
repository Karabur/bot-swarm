import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { notifyBotChatsChanged } from "../../hooks/useBotChats.js";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId, SessionId, WorldBot, WorldProject } from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { Icon } from "../../ui/Icon.js";
import { NoProjectIcon, ProjectIcon } from "../../ui/ProjectIcon.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { errorMessage } from "../../utils/errors.js";
import { botWorksInProject, type WorldStore } from "../../world-store.js";

/**
 * What the picker starts a chat from: a Project (it lists Bots; `null` is "No Project", where
 * every Bot can work) or a Bot (it lists Projects).
 */
export type ChatStartSubject = { projectId: ProjectId | null } | { botId: BotId };

/** Opens a chat: `sessionId` of `botId` in `projectId` (`null`: no Project). */
export type OpenChat = (botId: BotId, projectId: ProjectId | null, sessionId: SessionId) => void;

/** The label of the picker row that starts a chat without a Project. */
export const NO_PROJECT_LABEL = "No Project";

/**
 * One row of the picker: a Bot and a Project, and whether the Bot is in the Project. A
 * `projectId` of `null` is "No Project": the chat runs in the default working folder.
 */
export interface ChatStartOption {
  botId: BotId;
  projectId: ProjectId | null;
  /** The row shows this Bot (Project picker) or this Project (Bot picker). */
  bot?: WorldBot;
  project?: WorldProject;
  label: string;
  /** The Bot is already in the Project (always, for "No Project"): a click starts the chat. */
  member: boolean;
}

/**
 * The rows of the picker: first the Bots already in the Project (or, for a Bot, "No Project"
 * and the Projects the Bot is in), then the others that can join. Every Bot can work without a
 * Project. A Bot that belongs to one Project (a Project-scoped Bot) joins no other. Rows whose
 * label does not contain `query` are left out.
 */
export function chatStartOptions(
  world: WorldStore,
  subject: ChatStartSubject,
  query = "",
): ChatStartOption[] {
  const q = query.trim().toLowerCase();
  const matches = (...texts: Array<string | null | undefined>): boolean =>
    !q || texts.some((t) => t?.toLowerCase().includes(q));
  let options: ChatStartOption[];
  if ("projectId" in subject) {
    const { projectId } = subject;
    const member = (bot: WorldBot): boolean => projectId === null || botWorksInProject(bot, projectId);
    options = world
      .getBots()
      .filter((bot) => member(bot) || !bot.project_id)
      .filter((bot) => matches(bot.name, bot.role))
      .map((bot) => ({
        botId: bot.id,
        projectId,
        bot,
        label: bot.name,
        member: member(bot),
      }));
  } else {
    const bot = world.getBots().find((b) => b.id === subject.botId);
    if (!bot) return [];
    const noProject: ChatStartOption = {
      botId: bot.id,
      projectId: null,
      label: NO_PROJECT_LABEL,
      member: true,
    };
    options = [
      ...(matches(NO_PROJECT_LABEL) ? [noProject] : []),
      ...world
        .getProjects()
        .filter((project) => botWorksInProject(bot, project.id) || !bot.project_id)
        .filter((project) => matches(project.name))
        .map((project) => ({
          botId: bot.id,
          projectId: project.id,
          project,
          label: project.name,
          member: botWorksInProject(bot, project.id),
        })),
    ];
  }
  return [...options.filter((o) => o.member), ...options.filter((o) => !o.member)];
}

/**
 * Starts a new chat of `botId` in `projectId` (as `/new` does: the Bot's blank chat there is
 * reused) and returns its session. A `projectId` of `null` starts a chat without a Project, in
 * the default working folder. With `attach`, the Bot joins the Project first (a change of
 * `project.settings.toml`, which applies at once).
 */
export async function startProjectChat(
  client: SkinSdkClient,
  botId: BotId,
  projectId: ProjectId | null,
  attach: boolean,
): Promise<SessionId> {
  if (attach && projectId) {
    await client.project_attach_bot({ project_id: projectId, bot_id: botId });
  }
  const res = await client.chat_command_run({
    name: "new",
    args: "",
    bot_id: botId,
    project_id: projectId,
    session_id: null,
  });
  notifyBotChatsChanged(client, botId);
  return res.session_id;
}

/**
 * The popover of a "new chat" button. On a Project it lists Bots, on a Bot it lists Projects:
 * those already together first, then the rest, with a search box. A click on a pair that is
 * together opens a new chat; on another pair it asks first, inline, to add the Bot to the
 * Project. With `onBack`, a back button before the search box goes to the previous step.
 */
export function ChatStartPicker(props: {
  subject: ChatStartSubject;
  anchorRef: RefObject<HTMLElement | null>;
  onOpenChat: OpenChat;
  onClose: () => void;
  onBack?: () => void;
}): ReactNode {
  const { subject, onClose } = props;
  const world = useWorld();
  const client = useSkinClient();
  const searchRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => searchRef.current?.focus(), []);

  const byProject = "projectId" in subject;
  const options = chatStartOptions(world, subject, query);
  const activeIndex = Math.max(0, Math.min(active, options.length - 1));
  // Section headings: above the first Project row of each group ("No Project" has none).
  const firstMember = options.findIndex((o) => o.member && o.projectId !== null);
  const firstOther = options.findIndex((o) => !o.member);
  const subjectName = byProject
    ? subject.projectId === null
      ? NO_PROJECT_LABEL
      : (world.getProjects().find((p) => p.id === subject.projectId)?.name ?? subject.projectId)
    : (world.getBots().find((b) => b.id === subject.botId)?.name ?? subject.botId);
  const noProject = byProject && subject.projectId === null;

  async function start(option: ChatStartOption, attach: boolean): Promise<void> {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const sessionId = await startProjectChat(client, option.botId, option.projectId, attach);
      props.onOpenChat(option.botId, option.projectId, sessionId);
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  function pick(option: ChatStartOption): void {
    setError(null);
    if (option.member) void start(option, false);
    else setConfirming(keyOf(option));
  }

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      if (options.length === 0) return;
      const step = ev.key === "ArrowDown" ? 1 : options.length - 1;
      setActive((activeIndex + step) % options.length);
      setConfirming(null);
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const option = options[activeIndex];
      if (!option) return;
      if (confirming === keyOf(option)) void start(option, true);
      else pick(option);
    }
  }

  const sectionLabel = (member: boolean): string =>
    byProject
      ? member
        ? noProject
          ? "Bots"
          : `In ${subjectName}`
        : "Other Bots"
      : member
        ? `${subjectName}'s Projects`
        : "Other Projects";

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label={noProject ? "New chat without a Project" : `New chat with ${subjectName}`}
      className="bs-chat-picker"
      onClose={onClose}
    >
      <div className="bs-popover-head">
        {props.onBack && (
          <button
            type="button"
            className="bs-picker-back"
            data-action="picker-back"
            title="Back"
            aria-label="Back"
            onClick={props.onBack}
          >
            <Icon name="chevron-left" />
          </button>
        )}
        <input
          ref={searchRef}
          type="text"
          className="bs-popover-search"
          placeholder={byProject ? "Search Bots…" : "Search Projects…"}
          aria-label={byProject ? "Search Bots" : "Search Projects"}
          data-field="chat-picker-search"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(ev) => {
            setQuery(ev.target.value);
            setActive(0);
            setConfirming(null);
          }}
          onKeyDown={onKeyDown}
        />
      </div>
      <div className="bs-picker-list" role="listbox" aria-label={byProject ? "Bots" : "Projects"}>
        {options.length === 0 && (
          <div className="bs-popover-empty">{byProject ? "No Bot matches." : "No Project matches."}</div>
        )}
        {options.map((option, index) => (
          <PickerRow
            key={keyOf(option)}
            option={option}
            heading={
              (byProject ? index === 0 : index === firstMember) || index === firstOther
                ? sectionLabel(option.member)
                : undefined
            }
            active={index === activeIndex}
            confirming={confirming === keyOf(option)}
            busy={busy}
            botName={byProject ? option.label : subjectName}
            projectName={byProject ? subjectName : option.label}
            onHover={() => setActive(index)}
            onPick={() => pick(option)}
            onConfirm={() => void start(option, true)}
            onCancel={() => {
              setConfirming(null);
              searchRef.current?.focus();
            }}
          />
        ))}
      </div>
      {error && (
        <div className="bs-popover-note" role="alert" data-kind="error">
          {error}
        </div>
      )}
    </AnchoredPopover>
  );
}

function keyOf(option: ChatStartOption): string {
  return `${option.botId}|${option.projectId ?? ""}`;
}

function PickerRow(props: {
  option: ChatStartOption;
  heading?: string;
  active: boolean;
  confirming: boolean;
  busy: boolean;
  botName: string;
  projectName: string;
  onHover: () => void;
  onPick: () => void;
  onConfirm: () => void;
  onCancel: () => void;
}): ReactNode {
  const { option } = props;
  const confirmRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (props.confirming) confirmRef.current?.focus();
  }, [props.confirming]);
  const world = useWorld();
  const state = option.bot ? world.getBotAggregateState(option.bot.id).state : undefined;
  return (
    <>
      {props.heading && <div className="bs-picker-heading">{props.heading}</div>}
      <button
        type="button"
        role="option"
        className="bs-picker-row"
        data-picker-bot={option.botId}
        data-picker-project={option.projectId ?? ""}
        data-member={option.member}
        data-active={props.active}
        aria-selected={props.active}
        disabled={props.busy}
        onMouseEnter={props.onHover}
        onClick={props.onPick}
      >
        {option.bot ? (
          <StatusDot state={state ?? "idle"} />
        ) : option.projectId === null ? (
          <NoProjectIcon />
        ) : (
          <ProjectIcon project={option.project} />
        )}
        <span className="bs-picker-label">{option.label}</span>
        {option.bot?.role && <span className="bs-picker-sub">{option.bot.role}</span>}
        {option.projectId === null && <span className="bs-picker-sub">Default folder</span>}
      </button>
      {props.confirming && (
        <div className="bs-picker-confirm" data-confirm-for={keyOf(option)}>
          <span className="bs-picker-confirm-text">
            Add {props.botName} to {props.projectName}?
          </span>
          <div className="bs-picker-confirm-actions">
            <button
              ref={confirmRef}
              type="button"
              className="bs-btn bs-btn-primary"
              data-action="confirm-add-bot"
              disabled={props.busy}
              onClick={props.onConfirm}
            >
              Add bot to project
            </button>
            <button
              type="button"
              className="bs-btn"
              data-action="cancel-add-bot"
              disabled={props.busy}
              onClick={props.onCancel}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
    </>
  );
}
