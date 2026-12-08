import { useEffect, useReducer, type Dispatch } from "react";
import { useDirtyChange } from "../../hooks/useDirtyChange.js";
import { pendingConfigTrustNotice, type BotSaveResult } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type {
  BotId,
  BotWorkspaceFiles,
  MemoryEntrySummary,
  ProjectId,
  TriggerSpec,
} from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { replaceTriggersInToml } from "../../utils/toml.js";
import type { BotWorkspaceEditorProps } from "./BotWorkspaceEditor.js";

/** The workspace files that the editor shows as text: `SOUL.md`, `AGENTS.md` and `bot.toml`. */
export type WorkspaceFile = "soul" | "agents" | "toml";

export interface WorkspaceState {
  botId: BotId;
  requestedBotId: BotId;
  pendingBotId: BotId | null;
  projectId: ProjectId | null;
  files: Record<WorkspaceFile, string>;
  triggers: TriggerSpec[];
  memories: MemoryEntrySummary[];
  loading: boolean;
  saving: boolean;
  status: string | null;
  error: string | null;
  dirty: boolean;
  tomlHandEdited: boolean;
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

export interface BotWorkspace {
  state: WorkspaceState;
  dispatch: Dispatch<WorkspaceAction>;
  /** Saves the files in the editor. A Bot switch that waited for this save follows it. */
  save: () => Promise<void>;
}

function initialWorkspaceState(botId: BotId): WorkspaceState {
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

function startLoad(state: WorkspaceState): WorkspaceState {
  return { ...state, loading: true, error: null };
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

function markDirty(state: WorkspaceState): WorkspaceState {
  return state.dirty ? state : { ...state, dirty: true, status: null };
}

function withTriggers(state: WorkspaceState, triggers: TriggerSpec[]): WorkspaceState {
  if (state.tomlHandEdited) return state;
  return markDirty({
    ...state,
    triggers,
    files: { ...state.files, toml: replaceTriggersInToml(state.files.toml, triggers) },
  });
}

function workspaceReducer(state: WorkspaceState, action: WorkspaceAction): WorkspaceState {
  switch (action.type) {
    case "request": {
      const next = { ...state, requestedBotId: action.botId };
      if (action.botId === state.botId) return { ...next, pendingBotId: null };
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
      if (state.tomlHandEdited) return startLoad({ ...next, loadAttempt: next.loadAttempt + 1 });
      return next;
    }
  }
}

function saveStatus(res: BotSaveResult): string {
  if (res.pending_config_trust) return pendingConfigTrustNotice(res);
  return res.sha256 ? `Saved & trusted (${res.sha256.slice(0, 12)})` : "Workspace saved.";
}

/** The state of the Bot workspace editor: reads the workspace of the Bot and saves it. */
export function useBotWorkspace(props: BotWorkspaceEditorProps): BotWorkspace {
  const client = useSkinClient();
  const [state, dispatch] = useReducer(workspaceReducer, props.botId, initialWorkspaceState);

  if (props.botId !== state.requestedBotId) {
    dispatch({ type: "request", botId: props.botId });
  }

  useEffect(() => {
    if (!state.botId) return;
    let cancelled = false;
    client.bot_read_workspace({ bot_id: state.botId }).then(
      (files) => {
        if (!cancelled) dispatch({ type: "loaded", files });
      },
      (err: unknown) => {
        if (!cancelled) dispatch({ type: "loadFailed", error: errorMessage(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, state.botId, state.loadAttempt]);

  useDirtyChange(state.dirty, props.onDirtyChange);

  const save = async (): Promise<void> => {
    const { botId, projectId, files } = state;
    if (!botId) return;
    dispatch({ type: "saveStarted" });
    try {
      const res = await client.bot_save_workspace({
        bot_id: botId,
        project_id: projectId,
        soul_md: files.soul,
        agents_md: files.agents,
        bot_toml: files.toml,
      });
      dispatch({ type: "saved", status: saveStatus(res) });
    } catch (err) {
      dispatch({ type: "saveFailed", error: errorMessage(err) });
      return;
    }
    props.onSaved?.(botId);
  };

  return { state, dispatch, save };
}
