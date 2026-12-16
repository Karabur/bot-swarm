import { Fragment, useEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { useWorld } from "../../sdk-context.js";
import type { ProjectId, WorldProject } from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { Icon } from "../../ui/Icon.js";
import { NoProjectIcon, ProjectIcon } from "../../ui/ProjectIcon.js";
import { ChatStartPicker, NO_PROJECT_LABEL, type OpenChat } from "./ChatStartPicker.js";
import "./projects.css";

export interface NewChatBarProps {
  /** A new chat started from the "new chat" button. */
  onOpenChat?: OpenChat;
}

/** A row of the first step: "No Project" (`project` undefined) or a Project. */
interface ProjectChoice {
  projectId: ProjectId | null;
  project?: WorldProject;
  label: string;
}

/**
 * The top of the sidebar: a "new chat" button and a search box (the search does nothing yet).
 * The button opens a picker in two steps: first a Project ("No Project" first), then a Bot of
 * that Project. When both are chosen, the new chat starts and opens.
 */
export function NewChatBar(props: NewChatBarProps): ReactNode {
  const buttonRef = useRef<HTMLButtonElement>(null);
  // `undefined`: closed; "project": the first step; else the chosen Project (`null`: none).
  const [step, setStep] = useState<"project" | { projectId: ProjectId | null }>();
  const close = (): void => setStep(undefined);

  return (
    <div className="bs-root bs-new-chat-bar">
      <button
        ref={buttonRef}
        type="button"
        className="bs-new-chat-btn"
        data-action="new-chat"
        title="New chat"
        aria-label="New chat"
        aria-haspopup="dialog"
        aria-expanded={step !== undefined}
        onClick={() => setStep(step === undefined ? "project" : undefined)}
      >
        <Icon name="square-pen" />
      </button>
      <label className="bs-sidebar-search">
        <Icon name="search" />
        <input
          type="search"
          className="bs-sidebar-search-input"
          placeholder="Search"
          aria-label="Search"
          data-field="sidebar-search"
          autoComplete="off"
          spellCheck={false}
        />
      </label>
      {step === "project" && (
        <ProjectStep
          anchorRef={buttonRef}
          onPick={(projectId) => setStep({ projectId })}
          onClose={close}
        />
      )}
      {step !== undefined && step !== "project" && (
        <ChatStartPicker
          subject={{ projectId: step.projectId }}
          anchorRef={buttonRef}
          onOpenChat={(...args) => props.onOpenChat?.(...args)}
          onBack={() => setStep("project")}
          onClose={close}
        />
      )}
    </div>
  );
}

/** The first step of the "new chat" picker: "No Project" and the Projects, with a search box. */
function ProjectStep(props: {
  anchorRef: RefObject<HTMLElement | null>;
  onPick: (projectId: ProjectId | null) => void;
  onClose: () => void;
}): ReactNode {
  const world = useWorld();
  const searchRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);

  useEffect(() => searchRef.current?.focus(), []);

  const q = query.trim().toLowerCase();
  const choices: ProjectChoice[] = [
    { projectId: null, label: NO_PROJECT_LABEL },
    ...world.getProjects().map((project) => ({ projectId: project.id, project, label: project.name })),
  ].filter((choice) => !q || choice.label.toLowerCase().includes(q));
  const activeIndex = Math.max(0, Math.min(active, choices.length - 1));
  const firstProject = choices.findIndex((c) => c.projectId !== null);

  function onKeyDown(ev: KeyboardEvent<HTMLInputElement>): void {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      if (choices.length === 0) return;
      const step = ev.key === "ArrowDown" ? 1 : choices.length - 1;
      setActive((activeIndex + step) % choices.length);
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const choice = choices[activeIndex];
      if (choice) props.onPick(choice.projectId);
    }
  }

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label="New chat: choose a Project"
      className="bs-chat-picker"
      onClose={props.onClose}
    >
      <div className="bs-popover-head">
        <input
          ref={searchRef}
          type="text"
          className="bs-popover-search"
          placeholder="Search Projects…"
          aria-label="Search Projects"
          data-field="chat-picker-search"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(ev) => {
            setQuery(ev.target.value);
            setActive(0);
          }}
          onKeyDown={onKeyDown}
        />
      </div>
      <div className="bs-picker-list" role="listbox" aria-label="Projects">
        {choices.length === 0 && <div className="bs-popover-empty">No Project matches.</div>}
        {choices.map((choice, index) => (
          <Fragment key={choice.projectId ?? ""}>
            {index === firstProject && <div className="bs-picker-heading">Projects</div>}
            <button
              type="button"
              role="option"
              className="bs-picker-row"
              data-picker-project={choice.projectId ?? ""}
              data-active={index === activeIndex}
              aria-selected={index === activeIndex}
              onMouseEnter={() => setActive(index)}
              onClick={() => props.onPick(choice.projectId)}
            >
              {choice.projectId === null ? <NoProjectIcon /> : <ProjectIcon project={choice.project} />}
              <span className="bs-picker-label">{choice.label}</span>
              {choice.projectId === null && <span className="bs-picker-sub">Default folder</span>}
              <Icon name="chevron-right" className="bs-icon bs-picker-next" />
            </button>
          </Fragment>
        ))}
      </div>
    </AnchoredPopover>
  );
}
