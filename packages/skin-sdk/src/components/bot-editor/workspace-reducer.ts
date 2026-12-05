import type {
  BotId,
  BotWorkspaceFiles,
  MemoryEntrySummary,
  ProjectId,
  TriggerSpec,
} from "../../types.js";
import { replaceTriggersInToml } from "../../utils/toml.js";

/** The workspace files that the editor shows as text: `SOUL.md`, `AGENTS.md` and `bot.toml`. */
export type WorkspaceFile = "soul" | "agents" | "toml";

export interface WorkspaceState {
  /** The Bot in the editor. It stays while a switch waits for the user's answer. */
  botId: BotId;
  /** The Bot that the parent asked for last. */
  requestedBotId: BotId;
  /** A Bot switch waiting for the user to save or discard unsaved edits. */
  pendingBotId: BotId | null;
  /** Project of the Bot, from the last read (sent back on save). */
  projectId: ProjectId | null;
  files: Record<WorkspaceFile, string>;
  triggers: TriggerSpec[];
  memories: MemoryEntrySummary[];
  loading: boolean;
  saving: boolean;
  status: string | null;
  error: string | null;
  /** Unsaved edits since the last load or save. */
  dirty: boolean;
  /** `bot.toml` was typed into by hand, so the trigger list may no longer match it. */
  tomlHandEdited: boolean;
  /** Goes up by one to read the workspace of the same Bot again. */
  loadAttempt: number;
}

export type WorkspaceAction =
  | { type: "request"; botId: BotId }
  | { type: "keepEditing" }
  | { type: "discard" }
  | { type: "loaded"; files: BotWorkspaceFiles }
  | { type: "loadFailed"; error: string }
  | { type: "edit"; file: WorkspaceFile; text: string }
  | { type: "addTrigger"; trigger: TriggerSpec }
  | { type: "removeTrigger"; index: number }
  | { type: "saveStarted" }
  | { type: "saved"; status: string }
  | { type: "saveFailed"; error: string };

export function initialWorkspaceState(botId: BotId): WorkspaceState {
  return {
    botId,
    requestedBotId: botId,
    pendingBotId: null,
    projectId: null,
    files: { soul: "", agents: "", toml: "" },
    triggers: [],
    memories: [],
    loading: Boolean(botId),
    saving: false,
    status: null,
    error: null,
    dirty: false,
    tomlHandEdited: false,
    loadAttempt: 0,
  };
}

export function workspaceReducer(state: WorkspaceState, action: WorkspaceAction): WorkspaceState {
  switch (action.type) {
    case "request": {
      const next = { ...state, requestedBotId: action.botId };
      if (action.botId === state.botId) return { ...next, pendingBotId: null };
      // Switching to another Bot with unsaved edits does not drop them: the editor asks first
      // (Save / Discard / Keep editing) and switches after the answer (review-3 U12).
      if (state.dirty) return { ...next, pendingBotId: action.botId };
      return switchTo(next, action.botId);
    }
    case "keepEditing":
      return { ...state, pendingBotId: null };
    case "discard":
      return state.pendingBotId === null ? state : switchTo(state, state.pendingBotId);
    case "loaded": {
      const { files } = action;
      return {
        ...state,
        projectId: files.project_id ?? null,
        files: { soul: files.soul_md, agents: files.agents_md, toml: files.bot_toml },
        triggers: [...(files.manifest?.triggers ?? [])],
        memories: [...(files.recent_memories ?? [])],
        loading: false,
        dirty: false,
        tomlHandEdited: false,
      };
    }
    case "loadFailed":
      return { ...state, loading: false, error: action.error };
    case "edit":
      return markDirty({
        ...state,
        files: { ...state.files, [action.file]: action.text },
        tomlHandEdited: state.tomlHandEdited || action.file === "toml",
      });
    case "addTrigger":
      return withTriggers(state, [...state.triggers, action.trigger]);
    case "removeTrigger":
      return withTriggers(
        state,
        state.triggers.filter((_, index) => index !== action.index),
      );
    case "saveStarted":
      return { ...state, saving: true, error: null, status: null };
    case "saveFailed":
      return { ...state, saving: false, error: action.error };
    case "saved": {
      const next = { ...state, saving: false, dirty: false, status: action.status };
      if (state.pendingBotId !== null) return switchTo(next, state.pendingBotId);
      // The host parsed the hand-edited file: reload so the trigger list matches it.
      if (state.tomlHandEdited) return startLoad({ ...next, loadAttempt: next.loadAttempt + 1 });
      return next;
    }
  }
}

function switchTo(state: WorkspaceState, botId: BotId): WorkspaceState {
  const next = {
    ...state,
    botId,
    pendingBotId: null,
    dirty: false,
    tomlHandEdited: false,
    status: null,
  };
  return botId ? startLoad(next) : next;
}

function startLoad(state: WorkspaceState): WorkspaceState {
  return { ...state, loading: true, error: null };
}

function markDirty(state: WorkspaceState): WorkspaceState {
  return state.dirty ? state : { ...state, dirty: true, status: null };
}

/** Trigger list changed: write it back into `bot.toml` so the file is what is shown. */
function withTriggers(state: WorkspaceState, triggers: TriggerSpec[]): WorkspaceState {
  // After a hand edit of bot.toml the list may be stale; rewriting the file from it would
  // undo the edit. Save first: the host parses the file and the list reloads.
  if (state.tomlHandEdited) return state;
  return markDirty({
    ...state,
    triggers,
    files: { ...state.files, toml: replaceTriggersInToml(state.files.toml, triggers) },
  });
}
