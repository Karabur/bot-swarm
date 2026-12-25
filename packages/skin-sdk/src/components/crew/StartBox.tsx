import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId } from "../../types.js";
import { Icon } from "../../ui/Icon.js";
import { projectName } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import type { WorldStore } from "../../world-store.js";
import { outgoingImage, revokeObjectUrl } from "../chat/attachments.js";
import { botSlug, Composer } from "../chat/Composer.js";
import { ModelPicker } from "../chat/ModelPicker.js";
import { useDraft } from "../chat/useDraft.js";
import { botName } from "./parts.js";
import { startTopic, type TargetSubject, type TopicTarget } from "./start-topic.js";
import { TargetMenu } from "./TargetMenu.js";
import { type Door, type OpenPlace } from "./topics.js";

/** `@developer check the taxes`: the Bot, and the text without its name. */
function addressed(world: WorldStore, text: string): { botId: BotId; body: string } | undefined {
  const match = /^@([\w-]+)\s+/.exec(text);
  const bot = match && world.getBots().find((b) => botSlug(b).toLowerCase() === match[1].toLowerCase());
  return bot && match ? { botId: bot.id, body: text.slice(match[0].length).trim() } : undefined;
}

export interface StartBoxProps {
  /** The Bot of the page. */
  botId?: BotId;
  /** The Project of the page; `null`: General. */
  projectId?: ProjectId | null;
  door: Door;
  onOpen: OpenPlace;
  /** Text to put in the box. Change `id` for each text. */
  insert?: { id: number; text: string } | null;
  /** The page that holds the box. When given, the model popover is placed against it. */
  containerRef?: RefObject<HTMLDivElement | null>;
}

/**
 * The message box of a page and of the Overview. It always starts a new topic, and opens it.
 * What the page does not say, the user chooses beside the box: on the page of a Bot the Project
 * name (General at first), on the page of a Project "To" (Everyone at first), on the Overview "To"
 * (Crewmate at first, or `@name` at the start of the text).
 */
export function StartBox(props: StartBoxProps): ReactNode {
  const { botId, projectId } = props;
  const world = useWorld();
  const client = useSkinClient();
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const menuRef = useRef<HTMLButtonElement>(null);
  const draft = useDraft(`start:${botId ?? ""}|${projectId === null ? "general" : (projectId ?? "")}`);
  const [choice, setChoice] = useState<TopicTarget | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => inputRef.current?.focus(), []);

  const overview = !botId && projectId === undefined;
  const named = overview ? addressed(world, draft.text) : undefined;
  const target: TopicTarget = {
    botId: botId ?? named?.botId ?? (choice ? choice.botId : overview ? (world.getLeadBot()?.id ?? null) : null),
    projectId: projectId ?? (botId ? (choice?.projectId ?? null) : null),
  };
  const subject: TargetSubject | null = !botId
    ? { projectId: projectId ?? null }
    : projectId === undefined
      ? { botId }
      : null;

  const who = target.botId === null ? "everyone" : botName(world, target.botId);
  const about = target.projectId === null ? "" : ` about ${projectName(world, target.projectId)}`;
  const placeholder = overview
    ? "What do you need?"
    : `${target.botId === null ? "Write to" : "Start a new topic with"} ${who}${about}…`;

  async function send(): Promise<void> {
    const body = named?.body ?? draft.text.trim();
    const images = target.botId === null ? [] : draft.images;
    if (sending || (!body && images.length === 0)) return;
    setSending(true);
    setError(null);
    try {
      const place = await startTopic(client, target, body, await Promise.all(images.map(outgoingImage)));
      draft.setText("");
      draft.takeImages().forEach((image) => revokeObjectUrl(image.url));
      props.onOpen(place.kind === "topic" && place.projectId !== null ? { ...place, door: props.door } : place);
    } catch (err) {
      setError(errorMessage(err));
      setSending(false);
    }
  }

  return (
    <>
      <Composer
        mode="dm"
        projectId={projectId ?? undefined}
        recipient={who}
        placeholder={placeholder}
        leading={
          subject ? (
            <button
              ref={menuRef}
              type="button"
              className="bs-target-btn"
              data-action="choose-target"
              aria-haspopup="dialog"
              aria-expanded={menuOpen}
              onClick={() => setMenuOpen(!menuOpen)}
            >
              <span className="bs-cut">
                {"botId" in subject
                  ? projectName(world, target.projectId)
                  : `To: ${botName(world, target.botId)}`}
              </span>
              <Icon name="chevron-down" />
            </button>
          ) : null
        }
        draft={draft.text}
        onDraftChange={draft.setText}
        inputRef={inputRef}
        steerable={false}
        delivery="queue"
        onDeliveryChange={() => {}}
        sending={sending}
        onSend={() => void send()}
        images={target.botId === null ? undefined : draft.images}
        onAddImages={target.botId === null ? undefined : draft.addImages}
        onRemoveImage={draft.removeImage}
        imageError={draft.imageError}
        error={error}
        pendingInsert={props.insert}
        modelPicker={
          <ModelPicker
            botId={target.botId ?? undefined}
            projectId={target.projectId ?? undefined}
            containerRef={props.containerRef}
          />
        }
      />
      {menuOpen && subject && (
        <TargetMenu
          subject={subject}
          anchorRef={menuRef}
          onPick={(next) => {
            setChoice(next);
            // The choice wins over a name at the start of the text.
            if (named) draft.setText(named.body);
            inputRef.current?.focus();
          }}
          onClose={() => setMenuOpen(false)}
        />
      )}
    </>
  );
}
