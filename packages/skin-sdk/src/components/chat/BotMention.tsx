import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { BotId, ProjectId, WorldBot } from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { errorMessage } from "../../utils/errors.js";
import { botWorksInProject } from "../../world-store.js";

/** Opens a chat of `botId` in `projectId` (`null`: outside any Project). */
export type OpenBotChat = (botId: BotId, projectId: ProjectId | null) => void;

/** What a mention in a message needs: the Project of the chat, and how to open a chat. */
interface MentionScope {
  projectId: ProjectId | null;
  onOpenBotChat?: OpenBotChat;
}

const MentionContext = createContext<MentionScope>({ projectId: null });

/** Gives the mentions of the messages inside it the chat's Project and `onOpenBotChat`. */
export function MentionScopeProvider(props: MentionScope & { children: ReactNode }): ReactNode {
  const { projectId, onOpenBotChat } = props;
  const scope = useMemo(() => ({ projectId, onOpenBotChat }), [projectId, onOpenBotChat]);
  return <MentionContext value={scope}>{props.children}</MentionContext>;
}

/**
 * The Bot that `@name` names: by its id (`bot_writer`) or by its id without `bot_` (`writer`),
 * in any case, as Core matches mentions.
 */
export function botForMention(bots: WorldBot[], name: string): WorldBot | undefined {
  const needle = name.toLowerCase();
  return bots.find((bot) => {
    const id = bot.id.toLowerCase();
    return id === needle || id.replace(/^bot_/, "") === needle;
  });
}

/** `Markdown`'s `renderMention` for chat messages. */
export function renderBotMention(name: string, key: string): ReactNode {
  return <BotMention key={key} name={name} />;
}

/**
 * `@name` in a message. When it names a Bot and the chat can open chats, it is a button: a
 * click shows a popover with the Bot and "Chat with <Bot>", which opens the Bot's chat in this
 * chat's Project. A Bot that is not in the Project can join it first. Else it is plain text.
 */
export function BotMention({ name }: { name: string }): ReactNode {
  const world = useWorld();
  const scope = useContext(MentionContext);
  const anchorRef = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const bot = botForMention(world.getBots(), name);
  if (!bot || !scope.onOpenBotChat) return `@${name}`;
  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        className="bs-mention"
        data-mentioned-bot={bot.id}
        title={bot.name}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        @{name}
      </button>
      {open && (
        <MentionCard
          bot={bot}
          projectId={scope.projectId}
          anchorRef={anchorRef}
          onOpenBotChat={scope.onOpenBotChat}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}

function MentionCard(props: {
  bot: WorldBot;
  projectId: ProjectId | null;
  anchorRef: RefObject<HTMLButtonElement | null>;
  onOpenBotChat: OpenBotChat;
  onClose: () => void;
}): ReactNode {
  const { bot, projectId } = props;
  const world = useWorld();
  const client = useSkinClient();
  const actionRef = useRef<HTMLButtonElement>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => actionRef.current?.focus(), []);

  const project = projectId ? world.getProjects().find((p) => p.id === projectId) : undefined;
  const projectName = project?.name ?? projectId ?? "";
  const member = !projectId || botWorksInProject(bot, projectId);
  // A Bot that belongs to one Project joins no other.
  const canJoin = !member && !bot.project_id;
  const { state } = world.getBotAggregateState(bot.id);

  async function chat(): Promise<void> {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      if (!member && projectId) {
        await client.project_attach_bot({ project_id: projectId, bot_id: bot.id });
      }
      props.onOpenBotChat(bot.id, projectId);
      props.onClose();
    } catch (err) {
      setError(errorMessage(err));
      setBusy(false);
    }
  }

  return (
    <AnchoredPopover
      anchorRef={props.anchorRef}
      label={bot.name}
      placement="below"
      className="bs-mention-card"
      onClose={props.onClose}
    >
      <div className="bs-mention-card-head" data-mention-card={bot.id}>
        <StatusDot state={state} />
        <span className="bs-mention-card-name">{bot.name}</span>
        {bot.role && <span className="bs-mention-card-role">{bot.role}</span>}
      </div>
      {!member && (
        <div className="bs-popover-note">
          {canJoin
            ? `${bot.name} is not in ${projectName}. It joins the Project first.`
            : `${bot.name} works in another Project and cannot join ${projectName}.`}
        </div>
      )}
      {(member || canJoin) && (
        <div className="bs-mention-card-actions">
          <button
            ref={actionRef}
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="chat-with-bot"
            disabled={busy}
            onClick={() => void chat()}
          >
            {member ? `Chat with ${bot.name}` : `Add to ${projectName} and chat`}
          </button>
        </div>
      )}
      {error && (
        <div className="bs-popover-note" role="alert" data-kind="error">
          {error}
        </div>
      )}
    </AnchoredPopover>
  );
}
