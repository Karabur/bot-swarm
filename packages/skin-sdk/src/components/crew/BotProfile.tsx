import { useEffect, useRef, useState, type ReactNode } from "react";
import { useLoad } from "../../hooks/useLoad.js";
import { pendingConfigTrustNotice } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type {
  AccessGrantView,
  BotId,
  BotWorkspaceFiles,
  MemoryEntrySummary,
  ProjectId,
  WorldBot,
} from "../../types.js";
import { AnchoredPopover } from "../../ui/AnchoredPopover.js";
import { Icon } from "../../ui/Icon.js";
import { Markdown } from "../../ui/Markdown.js";
import { ProjectMark, projectName } from "../../ui/ProjectIcon.js";
import { errorMessage } from "../../utils/errors.js";
import { botWorksInProject } from "../../world-store.js";
import { useApprovals } from "../approvals/approvals-store.js";
import { describeRoutine } from "../bot-editor/triggers.js";
import { useDraft } from "../chat/useDraft.js";
import { FacePicker } from "./FacePicker.js";
import { Face } from "./parts.js";
import type { Topic } from "./topics.js";
import "./BotProfile.css";

/** Memories before "Show all". */
const MEMORIES_SHOWN = 5;

export interface BotProfileProps {
  botId: BotId;
  /** Every topic (`useCrewTopics`): a permission of one topic names it. */
  topics: Topic[];
  /** "Details": the files of the Bot, its model and its routines. */
  onOpenDetails?: (botId: BotId) => void;
}

/**
 * A page about a person: their face, name and job, who they are and how they work, the Projects
 * they are on, what they remember, what they may do, and their routines. The user corrects each
 * part in place.
 */
export function BotProfile(props: BotProfileProps): ReactNode {
  const world = useWorld();
  const bot = world.getBots().find((b) => b.id === props.botId);
  // Another Bot is another page: nothing of the previous one stays.
  return bot ? <Profile key={bot.id} {...props} bot={bot} /> : null;
}

/** The parts of the workspace that the profile changes. */
type Change = Partial<Pick<BotWorkspaceFiles, "soul_md" | "agents_md">> & { name?: string; role?: string };

function Profile({ bot, topics, onOpenDetails }: BotProfileProps & { bot: WorldBot }): ReactNode {
  const client = useSkinClient();
  const files = useLoad(() => client.bot_read_workspace({ bot_id: bot.id }), [client, bot.id]);
  const [notice, setNotice] = useState<string | null>(null);

  /** Reads the files again first: the Bot or an editor may have changed another part. */
  async function save(change: Change): Promise<void> {
    setNotice(null);
    const now = await client.bot_read_workspace({ bot_id: bot.id });
    const { name = now.manifest.name, role = now.manifest.role } = change;
    const result = await client.bot_save_workspace({
      bot_id: bot.id,
      project_id: now.project_id ?? null,
      soul_md: change.soul_md ?? now.soul_md,
      agents_md: change.agents_md ?? now.agents_md,
      manifest: { ...now.manifest, name, role: role || null },
    });
    if (result?.pending_config_trust) setNotice(pendingConfigTrustNotice(result));
    files.reload();
  }

  const { data } = files;
  const manifest = data?.manifest;
  const triggers = manifest?.triggers ?? [];
  return (
    <section className="bs-root bs-profile" aria-label={`About ${bot.name}`} data-profile={bot.id}>
      <ProfileHead bot={bot} ready={manifest !== undefined} onSave={save} />
      {notice && <div className="bs-banner">{notice}</div>}
      {files.error && <div className="bs-error">{files.error}</div>}
      {data && (
        <>
          <TextPart
            title="Who they are"
            draftKey={`profile:${bot.id}:soul`}
            text={data.soul_md}
            empty="Nothing yet. Write what kind of person they are."
            onSave={(soul_md) => save({ soul_md })}
          />
          <TextPart
            title="How they work"
            draftKey={`profile:${bot.id}:agents`}
            text={data.agents_md}
            empty="Nothing yet. Write how you want them to work."
            onSave={(agents_md) => save({ agents_md })}
          />
        </>
      )}
      <ProjectsPart bot={bot} />
      {data && <MemoryPart bot={bot} entries={data.recent_memories ?? []} onChanged={files.reload} />}
      <GrantsPart bot={bot} topics={topics} />
      {data && (
        <Part title="Routines">
          {triggers.length === 0 && <p className="bs-profile-empty">No routines.</p>}
          {triggers.map((trigger, index) => (
            <div key={index} className="bs-profile-item" data-routine={index}>
              <span className="bs-profile-text">
                {describeRoutine(trigger)}
                <span className="bs-profile-sub">
                  {"session_prompt" in trigger.action ? trigger.action.session_prompt : `Workflow: ${trigger.action.workflow}`}
                </span>
              </span>
            </div>
          ))}
        </Part>
      )}
      <Part title="Details">
        {manifest && (
          <p className="bs-profile-empty">
            Works with {[manifest.harness, manifest.model, manifest.effort].filter(Boolean).join(" · ")}
          </p>
        )}
        {onOpenDetails && (
          <button
            type="button"
            className="bs-profile-link"
            data-action="open-bot-details"
            onClick={() => onOpenDetails(bot.id)}
          >
            Files and routines
            <Icon name="chevron-right" />
          </button>
        )}
      </Part>
    </section>
  );
}

function Part({ title, action, children }: { title: string; action?: ReactNode; children: ReactNode }): ReactNode {
  return (
    <section className="bs-profile-part">
      <div className="bs-profile-part-head">
        <h4>{title}</h4>
        {action}
      </div>
      {children}
    </section>
  );
}

/** Runs one change at a time and keeps the message of the last one that failed. */
function useChange(): { busy: boolean; error: string | null; run: (change: () => Promise<unknown>) => Promise<boolean> } {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (change: () => Promise<unknown>): Promise<boolean> => {
    if (busy) return false;
    setBusy(true);
    setError(null);
    try {
      await change();
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, run };
}

function ChangeError({ error }: { error: string | null }): ReactNode {
  return error === null ? null : (
    <div className="bs-error" role="alert">
      {error}
    </div>
  );
}

function ProfileHead({
  bot,
  ready,
  onSave,
}: {
  bot: WorldBot;
  ready: boolean;
  onSave: (change: Change) => Promise<void>;
}): ReactNode {
  const faceRef = useRef<HTMLButtonElement>(null);
  const [picking, setPicking] = useState(false);
  const [edit, setEdit] = useState<{ name: string; role: string } | null>(null);
  const change = useChange();

  const store = async (): Promise<void> => {
    if (!edit?.name.trim()) return;
    if (await change.run(() => onSave({ name: edit.name.trim(), role: edit.role.trim() }))) setEdit(null);
  };
  const faceLabel = `Change the face of ${bot.name}`;
  return (
    <header className="bs-profile-head">
      <button
        ref={faceRef}
        type="button"
        className="bs-profile-face"
        data-action="pick-face"
        title={faceLabel}
        aria-label={faceLabel}
        aria-haspopup="dialog"
        aria-expanded={picking}
        onClick={() => setPicking(!picking)}
      >
        <Face botId={bot.id} size={56} />
      </button>
      {edit ? (
        <form
          className="bs-profile-names"
          onSubmit={(ev) => {
            ev.preventDefault();
            void store();
          }}
        >
          <input
            className="bs-input"
            data-field="bot-name"
            aria-label="Name"
            autoFocus
            value={edit.name}
            onChange={(ev) => setEdit({ ...edit, name: ev.target.value })}
          />
          <input
            className="bs-input"
            data-field="bot-role"
            aria-label="What they do"
            placeholder="What they do"
            value={edit.role}
            onChange={(ev) => setEdit({ ...edit, role: ev.target.value })}
          />
          <div className="bs-profile-actions">
            <button type="submit" className="bs-btn bs-btn-primary" disabled={change.busy || !edit.name.trim()}>
              Save
            </button>
            <button type="button" className="bs-btn" onClick={() => setEdit(null)}>
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <div className="bs-profile-names">
          <h3 className="bs-profile-name">{bot.name}</h3>
          <span className="bs-profile-sub">{bot.role || "No job yet"}</span>
          {ready && (
            <button
              type="button"
              className="bs-profile-link"
              data-action="edit-names"
              onClick={() => setEdit({ name: bot.name, role: bot.role ?? "" })}
            >
              Edit
            </button>
          )}
        </div>
      )}
      <ChangeError error={change.error} />
      {picking && <FacePicker bot={bot} anchorRef={faceRef} onClose={() => setPicking(false)} />}
    </header>
  );
}

/** A text about the Bot. "Edit" changes it in place; a text that is not saved is kept. */
function TextPart(props: {
  title: string;
  draftKey: string;
  text: string;
  empty: string;
  onSave: (text: string) => Promise<void>;
}): ReactNode {
  const { title, text } = props;
  const draft = useDraft(props.draftKey);
  const [editing, setEditing] = useState(draft.text !== "");
  const change = useChange();
  const close = (): void => {
    draft.setText("");
    setEditing(false);
  };
  if (editing) {
    return (
      <Part title={title}>
        <textarea
          className="bs-textarea bs-profile-area"
          aria-label={title}
          data-field={props.draftKey}
          autoFocus
          value={draft.text}
          onChange={(ev) => draft.setText(ev.target.value)}
        />
        <div className="bs-profile-actions">
          <button
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="save-text"
            disabled={change.busy}
            onClick={async () => {
              if (await change.run(() => props.onSave(draft.text))) close();
            }}
          >
            Save
          </button>
          <button type="button" className="bs-btn" onClick={close}>
            Cancel
          </button>
        </div>
        <ChangeError error={change.error} />
      </Part>
    );
  }
  return (
    <Part
      title={title}
      action={
        <button
          type="button"
          className="bs-profile-link"
          aria-label={`Edit: ${title}`}
          data-action="edit-text"
          onClick={() => {
            draft.setText(text);
            setEditing(true);
          }}
        >
          Edit
        </button>
      }
    >
      {text.trim() ? (
        <div className="bs-profile-prose">
          <Markdown text={text} />
        </div>
      ) : (
        <p className="bs-profile-empty">{props.empty}</p>
      )}
    </Part>
  );
}

function ProjectsPart({ bot }: { bot: WorldBot }): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const addRef = useRef<HTMLButtonElement>(null);
  const [adding, setAdding] = useState(false);
  const change = useChange();
  const all = world.getProjects();
  const on = all.filter((project) => botWorksInProject(bot, project.id));
  // A Bot that belongs to one Project joins no other, and cannot leave it.
  const free = bot.project_id || !bot.project_ids ? [] : all.filter((project) => !on.includes(project));
  const canLeave = (projectId: ProjectId): boolean => bot.project_ids?.includes(projectId) === true && !bot.project_id;

  return (
    <Part
      title="Projects"
      action={
        free.length > 0 && (
          <button
            ref={addRef}
            type="button"
            className="bs-profile-link"
            data-action="add-to-project"
            aria-haspopup="dialog"
            aria-expanded={adding}
            onClick={() => setAdding(!adding)}
          >
            Add
          </button>
        )
      }
    >
      {on.length === 0 && <p className="bs-profile-empty">On no Project. You can still ask them anything.</p>}
      {on.map((project) => (
        <div key={project.id} className="bs-profile-item" data-on-project={project.id}>
          <ProjectMark projectId={project.id} />
          <span className="bs-profile-text">{project.name}</span>
          {canLeave(project.id) && (
            <button
              type="button"
              className="bs-profile-link"
              data-action="leave-project"
              aria-label={`Remove from ${project.name}`}
              disabled={change.busy}
              onClick={() =>
                void change.run(() => client.project_detach_bot({ project_id: project.id, bot_id: bot.id }))
              }
            >
              Remove
            </button>
          )}
        </div>
      ))}
      <ChangeError error={change.error} />
      {adding && (
        <AnchoredPopover
          anchorRef={addRef}
          label={`Add ${bot.name} to a Project`}
          placement="below"
          onClose={() => setAdding(false)}
        >
          <div className="bs-picker-list bs-profile-menu">
            {free.map((project) => (
              <button
                key={project.id}
                type="button"
                className="bs-picker-row"
                data-add-project={project.id}
                onClick={() => {
                  setAdding(false);
                  void change.run(() => client.project_attach_bot({ project_id: project.id, bot_id: bot.id }));
                }}
              >
                <ProjectMark projectId={project.id} />
                <span className="bs-picker-label">{project.name}</span>
              </button>
            ))}
          </div>
        </AnchoredPopover>
      )}
    </Part>
  );
}

/** The title of a memory (its first heading, else its first line) and the text after it. */
function memoryParts(entry: MemoryEntrySummary): { title: string; body: string } {
  const [first = "", ...rest] = entry.content.trim().split("\n");
  return { title: first.replace(/^#+\s*/, "") || entry.file_name, body: rest.join("\n").trim() };
}

function MemoryPart({
  bot,
  entries,
  onChanged,
}: {
  bot: WorldBot;
  entries: MemoryEntrySummary[];
  onChanged: () => void;
}): ReactNode {
  const client = useSkinClient();
  const [all, setAll] = useState(false);
  const [confirming, setConfirming] = useState<string | null>(null);
  const change = useChange();
  const shown = all ? entries : entries.slice(0, MEMORIES_SHOWN);

  const forget = async (file_name: string): Promise<void> => {
    if (confirming !== file_name) return setConfirming(file_name);
    if (await change.run(() => client.bot_memory_forget({ bot_id: bot.id, file_name }))) onChanged();
    setConfirming(null);
  };
  return (
    <Part title="What they remember">
      {entries.length === 0 && <p className="bs-profile-empty">Nothing yet. They write down what they learn.</p>}
      {shown.map((entry) => {
        const { title, body } = memoryParts(entry);
        const sure = confirming === entry.file_name;
        return (
          <div key={entry.file_name} className="bs-profile-item" data-memory={entry.file_name}>
            {body ? (
              <details className="bs-profile-text">
                <summary>{title}</summary>
                <Markdown text={body} />
              </details>
            ) : (
              <span className="bs-profile-text">{title}</span>
            )}
            {/* It cannot be undone, so the button asks one time. */}
            <button
              type="button"
              className="bs-profile-link"
              data-action="forget"
              data-confirming={sure || undefined}
              aria-label={sure ? `Forget for good: ${title}` : `Forget: ${title}`}
              disabled={change.busy}
              onClick={() => void forget(entry.file_name)}
              onBlur={() => setConfirming(null)}
            >
              {sure ? "Forget for good?" : "Forget"}
            </button>
          </div>
        );
      })}
      {entries.length > shown.length && (
        <button type="button" className="bs-profile-link" data-action="all-memories" onClick={() => setAll(true)}>
          Show all {entries.length}
        </button>
      )}
      <ChangeError error={change.error} />
    </Part>
  );
}

function GrantsPart({ bot, topics }: { bot: WorldBot; topics: Topic[] }): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const approvals = useApprovals();
  const grants = useLoad(() => client.bot_grants_list({ bot_id: bot.id }), [client, bot.id]);
  const change = useChange();
  // An answer to a question of the Bot can give it a permission.
  const { reload } = grants;
  const seen = useRef(approvals);
  useEffect(() => {
    if (seen.current === approvals) return;
    seen.current = approvals;
    reload();
  }, [approvals]);

  const reach = (grant: AccessGrantView): string => {
    switch (grant.scope) {
      case "bot":
        return "Always";
      case "project":
        return `For all Bots in ${projectName(world, grant.scope_id)}. Settings changes it.`;
      case "global":
        return "For every Bot. Settings changes it.";
      default: {
        const topic = topics.find((t) => t.sessionId === grant.scope_id);
        return topic ? `Only in the topic “${topic.title}”` : "Only for one task";
      }
    }
  };
  const list = Array.isArray(grants.data) ? grants.data : [];
  return (
    <Part title="What they may do">
      {grants.error && <div className="bs-error">{grants.error}</div>}
      {grants.data !== undefined && list.length === 0 && (
        <p className="bs-profile-empty">Nothing extra. They ask you when they need more.</p>
      )}
      {list.map((grant) => (
        <div key={grant.id} className="bs-profile-item" data-grant={grant.id}>
          <span className="bs-profile-text">
            {grant.summary}
            <span className="bs-profile-sub">{reach(grant)}</span>
          </span>
          {grant.scope !== "project" && grant.scope !== "global" && (
            <button
              type="button"
              className="bs-profile-link"
              data-action="take-back"
              aria-label={`Take back: ${grant.summary}`}
              disabled={change.busy}
              onClick={async () => {
                await change.run(() => client.bot_grant_take_back({ bot_id: bot.id, grant_id: grant.id }));
                reload();
              }}
            >
              Take back
            </button>
          )}
        </div>
      ))}
      <ChangeError error={change.error} />
    </Part>
  );
}
