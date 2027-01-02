import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import { Face, botName } from "./parts.js";
import { targetOptions, type TargetOption, type TargetSubject, type TopicTarget } from "./start-topic.js";

/**
 * The menu behind "To: …" and the Project name of a start box. A choice that is not together yet (a
 * Bot that is not in the Project) asks first, inline, to add the Bot to the Project.
 */
export function TargetMenu(props: {
  subject: TargetSubject;
  anchorRef: RefObject<HTMLElement | null>;
  /** An optional context-specific title for the choices. */
  label?: string;
  /** Where the menu opens relative to the anchor (`below` by default). */
  placement?: "beside" | "below";
  onPick: (target: TopicTarget) => void;
  onClose: () => void;
}): ReactNode {
  const { subject } = props;
  const world = useWorld();
  const client = useSkinClient();
  const searchRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [confirming, setConfirming] = useState<TargetOption | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => searchRef.current?.focus(), []);

  const people = "projectId" in subject;
  const options = targetOptions(world, subject, query);
  const activeIndex = Math.max(0, Math.min(active, options.length - 1));
  const firstOther = options.findIndex((o) => !o.member);
  const label = props.label ?? (people ? "Whom do you want to ask?" : "What is it about?");

  function pick(option: TargetOption): void {
    setError(null);
    if (!option.member) {
      setConfirming(option);
      return;
    }
    props.onPick({ botId: option.botId, projectId: option.projectId });
    props.onClose();
  }

  async function addAndPick(option: TargetOption): Promise<void> {
    if (busy || !option.botId || !option.projectId) return;
    setBusy(true);
    setError(null);
    try {
      await client.project_attach_bot({ project_id: option.projectId, bot_id: option.botId });
      pick({ ...option, member: true });
    } catch (err) {
      setError(errorMessage(err));
      setBusy(false);
    }
  }

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      if (options.length === 0) return;
      setActive((activeIndex + (ev.key === "ArrowDown" ? 1 : options.length - 1)) % options.length);
      setConfirming(null);
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const option = options[activeIndex];
      if (option) pick(option);
    }
  }

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label={label}
      placement={props.placement ?? "below"}
      onClose={props.onClose}
    >
      <div className="bs-popover-head">
        <input
          ref={searchRef}
          type="text"
          className="bs-popover-search"
          placeholder={people ? "Find a Bot…" : "Find a Project…"}
          aria-label={people ? "Find a Bot" : "Find a Project"}
          data-field="target-search"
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
      <div className="bs-picker-list" role="listbox" aria-label={label}>
        {options.length === 0 && (
          <div className="bs-popover-empty">{people ? "Nobody has this name." : "No Project has this name."}</div>
        )}
        {options.map((option, index) => (
          <div key={`${option.botId}|${option.projectId}`} role="presentation">
            {index === firstOther && (
              <div className="bs-picker-heading">
                {people ? `Not in ${projectName(world, option.projectId)} yet` : "Other Projects"}
              </div>
            )}
            <button
              type="button"
              role="option"
              className="bs-picker-row"
              data-target-bot={option.botId ?? ""}
              data-target-project={option.projectId ?? ""}
              data-member={option.member}
              data-active={index === activeIndex}
              aria-selected={index === activeIndex}
              onMouseEnter={() => setActive(index)}
              onClick={() => pick(option)}
            >
              {people ? <Face botId={option.botId} size={22} /> : <ProjectMark projectId={option.projectId} />}
              <span className="bs-picker-label">{option.label}</span>
              {option.bot?.role && <span className="bs-picker-sub">{option.bot.role}</span>}
            </button>
            {confirming?.botId === option.botId && confirming.projectId === option.projectId && (
              <div className="bs-picker-confirm">
                <span className="bs-picker-confirm-text">
                  Add {botName(world, option.botId)} to {projectName(world, option.projectId)}?
                </span>
                <div className="bs-picker-confirm-actions">
                  <button
                    type="button"
                    autoFocus
                    className="bs-btn bs-btn-primary"
                    data-action="confirm-add-bot"
                    disabled={busy}
                    onClick={() => void addAndPick(option)}
                  >
                    Add to the Project
                  </button>
                  <button
                    type="button"
                    className="bs-btn"
                    data-action="cancel-add-bot"
                    onClick={() => setConfirming(null)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}
          </div>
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
